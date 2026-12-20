//! A vault HTML page in a centre tab (spec `v61-web-pane.md`): a Routine's
//! dashboard shown inside Thock, reloaded when its files change.
//!
//! The page is drawn by a native web view on macOS. The pane talks to it only
//! through [`WebPage`], so everything here runs in tests against a fake.

use std::cell::Cell;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use fs::Fs;
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    App, Bounds, Context, Element, ElementId, Entity, EventEmitter, FocusHandle, Focusable,
    GlobalElementId, Hitbox, HitboxBehavior, InspectorElementId, IntoElement, KeyContext, LayoutId,
    MouseDownEvent, Pixels, SharedString, Style, Subscription, Task, WeakEntity, Window, actions,
    div, prelude::*,
};
use http_client::http::{Response, StatusCode, header};
use menu::{Cancel, Confirm, SelectFirst, SelectLast, SelectNext, SelectPrevious};
use ui::{ActiveTheme as _, Color, Icon, IconSize, Label, LabelCommon as _, LabelSize, v_flex};
use util::ResultExt as _;
use workspace::item::{Item, ItemEvent, WeakItemHandle};
use workspace::{MultiWorkspace, MultiWorkspaceEvent, Workspace};

#[cfg(target_os = "macos")]
mod macos;

pub const WEB_PANE_KEY: &str = "ThockWebPane";

/// The scheme a page is served through; it never sees `file://`.
pub const SCHEME: &str = "thock-vault";

/// The page runs its own inline script and styles and reads its sibling files,
/// and reaches nothing on the network (§4.3).
pub const CONTENT_SECURITY_POLICY: &str =
    "default-src 'self' 'unsafe-inline' data: blob:; connect-src 'self'; form-action 'none'";

/// A skill that writes `data.js` and `index.html` together causes one reload.
const RELOAD_DEBOUNCE: Duration = Duration::from_millis(200);
const WATCH_LATENCY: Duration = Duration::from_millis(100);

/// How long after a click on the page a navigation still counts as the
/// person's. A page's own script cannot open the browser, which would carry
/// what it read out of the vault.
const CLICK_WINDOW: Duration = Duration::from_secs(2);

const DASHBOARD_ICON: &str = "icons/thock/dashboard.svg";

actions!(
    thock,
    [
        /// Opens the page shown in the web pane in your browser.
        OpenInBrowser,
        /// Reloads the page shown in the web pane.
        ReloadWebPane,
        /// Scrolls the web pane down half a page.
        ScrollWebPanePageDown,
        /// Scrolls the web pane up half a page.
        ScrollWebPanePageUp,
    ]
);

// Only macOS installs a page builder.
#[cfg_attr(not(target_os = "macos"), expect(unused_variables))]
pub fn init(cx: &mut App) {
    #[cfg(target_os = "macos")]
    set_page_builder(Rc::new(macos::build_page), cx);
}

/// Where a `browser` link opens (§4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkRoute {
    WebPane,
    SystemBrowser,
}

/// Whether a link's `open` is a web address rather than a vault path.
pub fn is_web_url(target: &str) -> bool {
    url::Url::parse(target).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
}

/// Decides where a `browser` link's resolved target opens: an HTML file inside
/// the vault goes to the pane where the platform has one, anything else to the
/// system browser.
pub fn route(target: &str, vault_root: &Path, supported: bool) -> LinkRoute {
    if !supported || is_web_url(target) {
        return LinkRoute::SystemBrowser;
    }
    let path = Path::new(target);
    let inside = path.is_absolute()
        && path.starts_with(vault_root)
        && path
            .components()
            .all(|component| !matches!(component, Component::ParentDir));
    let html = path.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm")
    });
    if inside && html {
        LinkRoute::WebPane
    } else {
        LinkRoute::SystemBrowser
    }
}

/// What the pane does with a navigation the page asks for (§4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Navigation {
    Allow,
    /// Cancelled in the pane and handed to the system browser.
    OpenExternally,
    Drop,
}

pub fn navigation_policy(url: &str) -> Navigation {
    match url::Url::parse(url) {
        Ok(url) if url.scheme() == SCHEME => Navigation::Allow,
        Ok(url) if matches!(url.scheme(), "http" | "https") => Navigation::OpenExternally,
        _ => Navigation::Drop,
    }
}

/// The page's address for a file in its folder.
pub fn page_url(file_name: &str) -> String {
    format!("{SCHEME}://pane/{}", urlencoding::encode(file_name))
}

/// Answers a request for `request_path` (the URL's path, still
/// percent-encoded) from the files of `folder` and nothing else.
pub async fn serve(fs: &dyn Fs, folder: &Path, request_path: &str) -> Response<Vec<u8>> {
    match read_inside(fs, folder, request_path).await {
        Some((path, body)) => respond(StatusCode::OK, content_type(&path), body),
        None => respond(
            StatusCode::NOT_FOUND,
            "text/plain; charset=utf-8",
            b"Not found".to_vec(),
        ),
    }
}

fn respond(status: StatusCode, content_type: &str, body: Vec<u8>) -> Response<Vec<u8>> {
    let mut response = Response::new(body);
    *response.status_mut() = status;
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CONTENT_TYPE, content_type),
        (header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY),
        // A reload must see the file as it is now.
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ] {
        if let Ok(value) = header::HeaderValue::from_str(value) {
            headers.insert(name, value);
        }
    }
    response
}

async fn read_inside(fs: &dyn Fs, folder: &Path, request_path: &str) -> Option<(PathBuf, Vec<u8>)> {
    let path = resolve_request_path(folder, request_path)?;
    // Symlinks are followed before the check, so one leading out is refused.
    let folder = fs.canonicalize(folder).await.ok()?;
    let real = fs.canonicalize(&path).await.ok()?;
    if !real.starts_with(&folder) {
        log::warn!("web pane refused {request_path:?}: it leads out of the page's folder");
        return None;
    }
    let body = fs.load_bytes(&real).await.ok()?;
    Some((real, body))
}

/// Joins a request path onto the folder one decoded segment at a time;
/// `None` for anything that could step out of it.
fn resolve_request_path(folder: &Path, request_path: &str) -> Option<PathBuf> {
    let mut path = folder.to_path_buf();
    let mut segments = 0;
    for segment in request_path
        .split('/')
        .filter(|segment| !segment.is_empty())
    {
        let decoded = urlencoding::decode(segment).ok()?;
        let unsafe_segment = decoded == "."
            || decoded == ".."
            || decoded.contains(['/', '\\', '\0'])
            || Path::new(decoded.as_ref()).is_absolute();
        if unsafe_segment {
            return None;
        }
        path.push(decoded.as_ref());
        segments += 1;
    }
    (segments > 0).then_some(path)
}

fn content_type(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase());
    match extension.as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("txt" | "md") => "text/plain; charset=utf-8",
        Some("csv") => "text/csv; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// A scroll the pane sends to the page while it keeps the keyboard (§4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageScroll {
    LineDown,
    LineUp,
    HalfPageDown,
    HalfPageUp,
    Top,
    Bottom,
}

impl PageScroll {
    pub fn script(self) -> &'static str {
        match self {
            Self::LineDown => "window.scrollBy(0, 40);",
            Self::LineUp => "window.scrollBy(0, -40);",
            Self::HalfPageDown => "window.scrollBy(0, window.innerHeight / 2);",
            Self::HalfPageUp => "window.scrollBy(0, -window.innerHeight / 2);",
            Self::Top => "window.scrollTo(0, 0);",
            Self::Bottom => "window.scrollTo(0, document.documentElement.scrollHeight);",
        }
    }
}

/// What the page tells the pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageEvent {
    /// `escape` pressed while the page had the keyboard.
    Escape,
    /// The person clicked the page, which took the keyboard.
    Clicked,
    /// The page asked to go to a web address, which only the system browser
    /// may open.
    OpenExternally(String),
}

/// The native page behind the pane.
pub trait WebPage {
    /// Places the page at window-relative bounds and shows it; `None` hides it.
    fn set_frame(&self, frame: Option<Bounds<Pixels>>);
    fn reload(&self) -> Result<()>;
    fn scroll(&self, scroll: PageScroll) -> Result<()>;
    /// Gives the keyboard to the page.
    fn take_keyboard(&self) -> Result<()>;
    /// Gives the keyboard back to Thock, if the page has it.
    fn release_keyboard(&self);
}

/// What a page is built from.
pub struct PageSetup {
    pub fs: Arc<dyn Fs>,
    /// The folder the page may read, the one holding its HTML file.
    pub folder: PathBuf,
    pub file_name: String,
    pub events: mpsc::UnboundedSender<PageEvent>,
}

pub type BuildPage = Rc<dyn Fn(PageSetup, &mut Window, &mut App) -> Result<Box<dyn WebPage>>>;

struct PageBuilder(BuildPage);

impl gpui::Global for PageBuilder {}

/// Installs what builds pages; a platform without one opens `browser` links in
/// the system browser.
pub fn set_page_builder(build: BuildPage, cx: &mut App) {
    cx.set_global(PageBuilder(build));
}

pub fn is_supported(cx: &App) -> bool {
    cx.has_global::<PageBuilder>()
}

pub struct WebPaneView {
    workspace: WeakEntity<Workspace>,
    fs: Arc<dyn Fs>,
    path: PathBuf,
    title: SharedString,
    page: Result<Box<dyn WebPage>, SharedString>,
    file_present: bool,
    /// Whether the native view was last placed on screen; set by the element.
    placed: Rc<Cell<bool>>,
    last_click: Option<Instant>,
    watching_modal: bool,
    focus_handle: FocusHandle,
    /// The tab that was active when the pane opened; `escape` returns to it.
    previous_item: Option<Box<dyn WeakItemHandle>>,
    pending_reload: Option<Task<()>>,
    _tasks: Vec<Task<Result<()>>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ItemEvent> for WebPaneView {}

impl Focusable for WebPaneView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for WebPaneView {
    type Event = ItemEvent;

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        self.title.clone()
    }

    fn tab_tooltip_text(&self, _cx: &App) -> Option<SharedString> {
        Some(self.path.to_string_lossy().into_owned().into())
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::from_path(DASHBOARD_ICON))
    }

    fn telemetry_event_text(&self) -> Option<&'static str> {
        None
    }

    fn show_toolbar(&self) -> bool {
        false
    }

    fn deactivated(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.hide_page();
    }

    fn on_removed(&self, _cx: &mut Context<Self>) {
        self.hide_page();
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        f(*event)
    }
}

impl WebPaneView {
    /// Shows the vault HTML file at `path`, in the tab already showing it if
    /// there is one. `title` is the link's name.
    pub fn open(
        workspace: &mut Workspace,
        path: PathBuf,
        title: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let existing = workspace
            .items_of_type::<WebPaneView>(cx)
            .find(|view| view.read(cx).path == path);
        if let Some(existing) = existing {
            workspace.activate_item(&existing, true, true, window, cx);
            return;
        }
        let previous_item = workspace.active_item(cx).map(|item| item.downgrade_item());
        let fs = workspace.project().read(cx).fs().clone();
        let workspace_handle = workspace.weak_handle();
        let view = cx.new(|cx| {
            let mut view = WebPaneView::new(workspace_handle, fs, path, title, window, cx);
            view.previous_item = previous_item;
            view
        });
        workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
    }

    fn new(
        workspace: WeakEntity<Workspace>,
        fs: Arc<dyn Fs>,
        path: PathBuf,
        title: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let folder = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let title = title.unwrap_or_else(|| file_name.clone().into());
        let (events, mut incoming) = mpsc::unbounded();
        let build = cx
            .try_global::<PageBuilder>()
            .map(|builder| builder.0.clone());
        let page = match build {
            Some(build) => {
                let setup = PageSetup {
                    fs: fs.clone(),
                    folder: folder.clone(),
                    file_name,
                    events,
                };
                build(setup, window, cx).map_err(|error| {
                    log::error!("web pane couldn't show {path:?}: {error:#}");
                    SharedString::from(format!("Couldn't show this page: {error:#}"))
                })
            }
            None => Err("Pages can't be shown inside Thock on this computer.".into()),
        };

        let page_events = cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = incoming.next().await {
                this.update_in(cx, |this, window, cx| {
                    this.handle_page_event(event, window, cx)
                })?;
            }
            Ok(())
        });
        let watch = cx.spawn({
            let fs = fs.clone();
            async move |this, cx| {
                let (mut changes, _watcher) = fs.watch(&folder, WATCH_LATENCY).await;
                while changes.next().await.is_some() {
                    this.update(cx, |this, cx| this.schedule_reload(cx))?;
                }
                Ok(())
            }
        });

        let focus_handle = cx.focus_handle();
        let mut subscriptions = vec![cx.on_focus_out(&focus_handle, window, |this, _, _, _| {
            // Focus moved from code or to another view: typing must follow it.
            if let Ok(page) = &this.page {
                page.release_keyboard();
            }
        })];
        if let Some(workspace) = workspace.upgrade() {
            subscriptions.push(cx.subscribe_in(
                &workspace,
                window,
                |this, _, event: &workspace::Event, window, cx| match event {
                    workspace::Event::ModalOpened => {
                        this.hide_page();
                        cx.notify();
                    }
                    _ => this.check_still_shown(window, cx),
                },
            ));
        }
        if let Some(Some(multi_workspace)) = window.root::<MultiWorkspace>() {
            subscriptions.push(cx.subscribe_in(
                &multi_workspace,
                window,
                |this, _, event: &MultiWorkspaceEvent, window, cx| {
                    if let MultiWorkspaceEvent::ActiveWorkspaceChanged { .. } = event {
                        this.check_still_shown(window, cx);
                    }
                },
            ));
        }
        subscriptions.push(cx.on_release(|this, _| this.hide_page()));

        let mut this = Self {
            workspace,
            fs,
            path,
            title,
            page,
            file_present: true,
            placed: Rc::new(Cell::new(false)),
            last_click: None,
            watching_modal: false,
            focus_handle,
            previous_item: None,
            pending_reload: None,
            _tasks: vec![page_events, watch],
            _subscriptions: subscriptions,
        };
        this.refresh_presence(false, cx);
        this
    }

    fn hide_page(&self) {
        if let Ok(page) = &self.page {
            page.set_frame(None);
        }
        self.placed.set(false);
    }

    /// The native view is not part of GPUI's scene, so after anything that
    /// may have taken the pane off screen, the window is redrawn in full and
    /// the page is hidden unless that frame placed it again.
    fn check_still_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.placed.get() {
            return;
        }
        window.refresh();
        let this = cx.weak_entity();
        // Frame callbacks run before the frame they precede is drawn.
        window.on_next_frame(move |window, cx| {
            let Some(placed) = this.read_with(cx, |this, _| this.placed.clone()).log_err() else {
                return;
            };
            placed.set(false);
            window.on_next_frame(move |_, cx| {
                if !placed.get() {
                    this.update(cx, |this, _| this.hide_page()).log_err();
                }
            });
        });
    }

    /// While a modal covers the pane the page stays hidden; this brings it
    /// back once the modal is gone.
    fn watch_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.watching_modal {
            return;
        }
        self.watching_modal = true;
        poll_modal(cx.weak_entity(), window);
    }

    fn modal_open(&self, cx: &App) -> bool {
        self.workspace
            .upgrade()
            .is_some_and(|workspace| workspace.read(cx).has_modal(cx))
    }

    fn schedule_reload(&mut self, cx: &mut Context<Self>) {
        let fs = self.fs.clone();
        let path = self.path.clone();
        self.pending_reload = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RELOAD_DEBOUNCE).await;
            let present = fs.is_file(&path).await;
            this.update(cx, |this, cx| {
                this.file_present = present;
                if present {
                    this.reload(cx);
                }
                cx.notify();
            })
            .log_err();
        }));
    }

    /// Re-reads whether the file exists, reloading the page when `reload`.
    fn refresh_presence(&mut self, reload: bool, cx: &mut Context<Self>) {
        let fs = self.fs.clone();
        let path = self.path.clone();
        cx.spawn(async move |this, cx| {
            let present = fs.is_file(&path).await;
            this.update(cx, |this, cx| {
                this.file_present = present;
                if present && reload {
                    this.reload(cx);
                }
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let Ok(page) = &self.page else {
            return;
        };
        if let Err(error) = page.reload() {
            self.show_error(format!("Couldn't reload {}: {error:#}", self.title), cx);
        }
    }

    fn show_error(&self, message: String, cx: &mut Context<Self>) {
        log::error!("{message}");
        let workspace = self.workspace.clone();
        cx.defer(move |cx| {
            workspace
                .update(cx, |workspace, cx| workspace.show_error(message, cx))
                .log_err();
        });
    }

    fn handle_page_event(&mut self, event: PageEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            PageEvent::Escape => {
                if let Ok(page) = &self.page {
                    page.release_keyboard();
                }
                window.focus(&self.focus_handle, cx);
            }
            PageEvent::Clicked => {
                self.last_click = Some(Instant::now());
                // The page took the keyboard; GPUI focus follows so that the
                // pane's pane activates and leaving it gives the keyboard back.
                window.focus(&self.focus_handle, cx);
            }
            PageEvent::OpenExternally(url) => {
                let clicked = self
                    .last_click
                    .is_some_and(|click| click.elapsed() <= CLICK_WINDOW);
                if clicked && navigation_policy(&url) == Navigation::OpenExternally {
                    cx.open_url(&url);
                } else {
                    log::info!("web pane dropped a navigation to {url:?} the person didn't click");
                }
            }
        }
    }

    fn scroll(&mut self, scroll: PageScroll, cx: &mut Context<Self>) {
        if let Ok(page) = &self.page
            && let Err(error) = page.scroll(scroll)
        {
            self.show_error(format!("Couldn't scroll {}: {error:#}", self.title), cx);
        }
    }

    fn confirm(&mut self, _: &Confirm, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.file_present {
            return;
        }
        if let Ok(page) = &self.page
            && let Err(error) = page.take_keyboard()
        {
            self.show_error(format!("Couldn't focus {}: {error:#}", self.title), cx);
        }
    }

    /// `escape` on the pane returns to the tab that was active before.
    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        let previous = self.previous_item.as_ref().map(|item| item.boxed_clone());
        // Activating another item deactivates this one from inside the
        // workspace, which must not be entered from this update.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    match previous.and_then(|item| item.upgrade()) {
                        Some(item) => {
                            workspace.activate_item(item.as_ref(), true, true, window, cx);
                        }
                        None => workspace.focus_center_pane(window, cx),
                    }
                })
                .log_err();
        });
    }

    fn open_in_browser(&mut self, _: &OpenInBrowser, _: &mut Window, cx: &mut Context<Self>) {
        cx.open_with_system(&self.path);
    }

    fn reload_action(&mut self, _: &ReloadWebPane, _: &mut Window, cx: &mut Context<Self>) {
        self.refresh_presence(true, cx);
    }

    fn render_message(&self, title: SharedString, detail: SharedString) -> impl IntoElement {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                Icon::from_path(DASHBOARD_ICON)
                    .size(IconSize::XLarge)
                    .color(Color::Muted),
            )
            .child(Label::new(title))
            .child(
                Label::new(detail)
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
    }
}

fn poll_modal(this: WeakEntity<WebPaneView>, window: &mut Window) {
    window.on_next_frame(move |window, cx| {
        let still_open = this
            .read_with(cx, |this, cx| this.modal_open(cx))
            .unwrap_or(false);
        if still_open {
            poll_modal(this, window);
            return;
        }
        this.update(cx, |this, cx| {
            this.watching_modal = false;
            cx.notify();
        })
        .log_err();
        window.refresh();
    });
}

fn key_context() -> KeyContext {
    let mut context = KeyContext::new_with_defaults();
    context.add(WEB_PANE_KEY);
    context.add("menu");
    context
}

impl Render for WebPaneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let covered = self.modal_open(cx);
        if covered {
            self.watch_modal(window, cx);
        }
        let file_name: SharedString = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
            .into();
        let content = match &self.page {
            _ if !self.file_present => {
                self.hide_page();
                self.render_message(
                    format!("{file_name} isn't there").into(),
                    format!(
                        "{} will show again when the file is back.",
                        self.path.display()
                    )
                    .into(),
                )
                .into_any_element()
            }
            Err(message) => self
                .render_message(file_name, message.clone())
                .into_any_element(),
            Ok(_) if covered => {
                // The native view would draw over the modal; a still
                // placeholder stands in until it closes.
                self.hide_page();
                div().size_full().into_any_element()
            }
            Ok(_) => PageElement {
                view: cx.entity(),
                placed: self.placed.clone(),
            }
            .into_any_element(),
        };
        div()
            .key_context(key_context())
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .on_action(
                cx.listener(|this, _: &SelectNext, _, cx| this.scroll(PageScroll::LineDown, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectPrevious, _, cx| this.scroll(PageScroll::LineUp, cx)),
            )
            .on_action(cx.listener(|this, _: &ScrollWebPanePageDown, _, cx| {
                this.scroll(PageScroll::HalfPageDown, cx)
            }))
            .on_action(cx.listener(|this, _: &ScrollWebPanePageUp, _, cx| {
                this.scroll(PageScroll::HalfPageUp, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.scroll(PageScroll::Top, cx)))
            .on_action(
                cx.listener(|this, _: &SelectLast, _, cx| this.scroll(PageScroll::Bottom, cx)),
            )
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::open_in_browser))
            .on_action(cx.listener(Self::reload_action))
            .child(content)
    }
}

/// Moves the native view to where GPUI laid the pane out, on every frame
/// that draws it.
struct PageElement {
    view: Entity<WebPaneView>,
    placed: Rc<Cell<bool>>,
}

impl IntoElement for PageElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for PageElement {
    type RequestLayoutState = ();
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let style = Style {
            size: gpui::Size::full(),
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let Ok(page) = &self.view.read(cx).page else {
            return None;
        };
        let visible = bounds.intersect(&window.content_mask().bounds);
        if visible.is_empty() {
            page.set_frame(None);
            self.placed.set(false);
            return None;
        }
        page.set_frame(Some(bounds));
        self.placed.set(true);
        // The native view covers this area, so GPUI below it takes no clicks.
        Some(window.insert_hitbox(visible, HitboxBehavior::BlockMouse))
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        _: &mut App,
    ) {
        let view = self.view.downgrade();
        // A click on Thock outside the page gives the keyboard back.
        window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
            if phase.bubble() && !bounds.contains(&event.position) {
                view.read_with(cx, |view, _| {
                    if let Ok(page) = &view.page {
                        page.release_keyboard();
                    }
                })
                .log_err();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::{KeyBinding as GpuiKeyBinding, TestAppContext, VisualTestContext};
    use project::Project;
    use serde_json::json;
    use settings::{KeymapFile, KeymapFileLoadResult, SettingsStore};
    use std::cell::RefCell;

    #[test]
    fn routes_vault_html_to_the_pane_where_supported() {
        let vault = Path::new("/vault");
        let cases = [
            ("/vault/weekly/site/index.html", LinkRoute::WebPane),
            ("/vault/weekly/site/INDEX.HTM", LinkRoute::WebPane),
            ("/vault/finance/ledger.csv", LinkRoute::SystemBrowser),
            ("/elsewhere/site/index.html", LinkRoute::SystemBrowser),
            ("/vault/../elsewhere/index.html", LinkRoute::SystemBrowser),
            ("https://example.com/index.html", LinkRoute::SystemBrowser),
        ];
        for (target, expected) in cases {
            assert_eq!(route(target, vault, true), expected, "{target}");
            assert_eq!(
                route(target, vault, false),
                LinkRoute::SystemBrowser,
                "{target} on a platform without the pane"
            );
        }
    }

    #[test]
    fn navigation_stays_in_the_scheme() {
        assert_eq!(
            navigation_policy("thock-vault://pane/index.html"),
            Navigation::Allow
        );
        assert_eq!(
            navigation_policy("https://github.com/pulls"),
            Navigation::OpenExternally
        );
        assert_eq!(
            navigation_policy("http://example.com"),
            Navigation::OpenExternally
        );
        for url in [
            "file:///etc/passwd",
            "about:blank",
            "data:text/html,hi",
            "javascript:alert(1)",
            "not a url",
        ] {
            assert_eq!(navigation_policy(url), Navigation::Drop, "{url}");
        }
    }

    #[test]
    fn page_urls_are_in_the_scheme() {
        assert_eq!(page_url("index.html"), "thock-vault://pane/index.html");
        assert_eq!(
            page_url("my week.html"),
            "thock-vault://pane/my%20week.html"
        );
        assert_eq!(
            navigation_policy(&page_url("my week.html")),
            Navigation::Allow
        );
    }

    async fn site_fs(cx: &mut TestAppContext) -> Arc<FakeFs> {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            json!({
                "weekly": { "site": {
                    "index.html": "<html><script src=\"data.js\"></script></html>",
                    "data.js": "window.DATA = {};",
                    "assets": { "style.css": "body {}" },
                } },
                "health": { "secret.md": "private" },
            }),
        )
        .await;
        fs.insert_symlink(
            "/vault/weekly/site/leak.md",
            PathBuf::from("/vault/health/secret.md"),
        )
        .await;
        fs
    }

    fn header(response: &Response<Vec<u8>>, name: header::HeaderName) -> &str {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
    }

    #[gpui::test]
    async fn serves_the_folder_and_nothing_else(cx: &mut TestAppContext) {
        let fs = site_fs(cx).await;
        let folder = Path::new("/vault/weekly/site");

        let index = serve(fs.as_ref(), folder, "/index.html").await;
        assert_eq!(index.status(), StatusCode::OK);
        assert_eq!(
            header(&index, header::CONTENT_TYPE),
            "text/html; charset=utf-8"
        );
        assert!(String::from_utf8_lossy(index.body()).contains("data.js"));

        let data = serve(fs.as_ref(), folder, "/data.js").await;
        assert_eq!(data.status(), StatusCode::OK);
        assert_eq!(
            header(&data, header::CONTENT_TYPE),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(data.body(), b"window.DATA = {};");

        let nested = serve(fs.as_ref(), folder, "/assets/style.css").await;
        assert_eq!(nested.status(), StatusCode::OK);
        assert_eq!(
            header(&nested, header::CONTENT_TYPE),
            "text/css; charset=utf-8"
        );

        for refused in [
            "/../health/secret.md",
            "/assets/../../health/secret.md",
            "/%2e%2e/health/secret.md",
            "/%2E%2E%2Fhealth%2Fsecret.md",
            "/%2Fvault%2Fhealth%2Fsecret.md",
            "/vault/health/secret.md",
            "/leak.md",
            "/missing.js",
            "/",
            "/assets",
        ] {
            let response = serve(fs.as_ref(), folder, refused).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{refused}");
            assert!(response.body().len() < 32, "{refused} leaked a body");
        }

        for path in [
            "/index.html",
            "/data.js",
            "/../health/secret.md",
            "/leak.md",
        ] {
            let response = serve(fs.as_ref(), folder, path).await;
            assert_eq!(
                header(&response, header::CONTENT_SECURITY_POLICY),
                CONTENT_SECURITY_POLICY,
                "{path}"
            );
        }
    }

    #[derive(Debug, Clone, PartialEq)]
    enum Command {
        Scroll(PageScroll),
        Reload,
        TakeKeyboard,
    }

    #[derive(Default)]
    struct FakePage {
        commands: Rc<RefCell<Vec<Command>>>,
    }

    impl WebPage for FakePage {
        fn set_frame(&self, _frame: Option<Bounds<Pixels>>) {}

        fn reload(&self) -> Result<()> {
            self.commands.borrow_mut().push(Command::Reload);
            Ok(())
        }

        fn scroll(&self, scroll: PageScroll) -> Result<()> {
            self.commands.borrow_mut().push(Command::Scroll(scroll));
            Ok(())
        }

        fn take_keyboard(&self) -> Result<()> {
            self.commands.borrow_mut().push(Command::TakeKeyboard);
            Ok(())
        }

        fn release_keyboard(&self) {}
    }

    fn keymap_bindings(content: &str, cx: &App) -> Vec<GpuiKeyBinding> {
        match KeymapFile::load(content, cx) {
            KeymapFileLoadResult::Success { key_bindings } => key_bindings,
            // Actions from crates this one doesn't link are expected to be
            // missing here; the app crate's keymap guard checks every name.
            KeymapFileLoadResult::SomeFailedToLoad { key_bindings, .. } => key_bindings,
            KeymapFileLoadResult::JsonParseFailure { error } => panic!("bad keymap: {error}"),
        }
    }

    struct Setup {
        fs: Arc<FakeFs>,
        workspace: Entity<Workspace>,
        commands: Rc<RefCell<Vec<Command>>>,
        events: Rc<RefCell<Option<mpsc::UnboundedSender<PageEvent>>>>,
        cx: VisualTestContext,
    }

    const INDEX: &str = "/vault/weekly/site/index.html";

    async fn setup(cx: &mut TestAppContext) -> Setup {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            release_channel::init(semver::Version::new(0, 0, 0), cx);
            editor::init(cx);
            for keymap in [
                include_str!("../../../assets/keymaps/default-macos.json"),
                include_str!("../../../assets/keymaps/vim.json"),
            ] {
                let bindings = keymap_bindings(keymap, cx);
                cx.bind_keys(bindings);
            }
            // `vim::MenuSelectNext` lives in the vim crate, which this crate
            // doesn't link; it dispatches the `menu::` action.
            cx.bind_keys([
                GpuiKeyBinding::new("j", SelectNext, Some(WEB_PANE_KEY)),
                GpuiKeyBinding::new("k", SelectPrevious, Some(WEB_PANE_KEY)),
            ]);
        });
        let commands: Rc<RefCell<Vec<Command>>> = Default::default();
        let events: Rc<RefCell<Option<mpsc::UnboundedSender<PageEvent>>>> = Default::default();
        cx.update(|cx| {
            let commands = commands.clone();
            let events = events.clone();
            set_page_builder(
                Rc::new(move |setup: PageSetup, _: &mut Window, _: &mut App| {
                    events.replace(Some(setup.events));
                    Ok(Box::new(FakePage {
                        commands: commands.clone(),
                    }) as Box<dyn WebPage>)
                }),
                cx,
            );
        });

        let fs = site_fs(cx).await;
        fs.insert_tree("/vault/daily", json!({ "2026-12-15.md": "# Today\n" }))
            .await;
        let project = Project::test(fs.clone(), [Path::new("/vault")], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let mut cx = cx.clone();
        let workspace = multi_workspace.read_with(&cx, |multi, _| multi.workspace().clone());
        cx.run_until_parked();
        let note = project
            .read_with(&cx, |project, cx| {
                project.find_project_path("/vault/daily/2026-12-15.md", cx)
            })
            .unwrap();
        workspace
            .update_in(&mut cx, |workspace, window, cx| {
                workspace.open_path(note, None, true, window, cx)
            })
            .await
            .unwrap();
        cx.run_until_parked();
        Setup {
            fs,
            workspace,
            commands,
            events,
            cx,
        }
    }

    fn open_dashboard(setup: &mut Setup) {
        setup
            .workspace
            .update_in(&mut setup.cx, |workspace, window, cx| {
                WebPaneView::open(
                    workspace,
                    PathBuf::from(INDEX),
                    Some("Weekly Dashboard".into()),
                    window,
                    cx,
                );
            });
        setup.cx.run_until_parked();
    }

    fn pane_view(setup: &Setup) -> Entity<WebPaneView> {
        setup.workspace.read_with(&setup.cx, |workspace, cx| {
            workspace
                .items_of_type::<WebPaneView>(cx)
                .next()
                .expect("the web pane is open")
        })
    }

    fn take_commands(setup: &Setup) -> Vec<Command> {
        setup.commands.borrow_mut().drain(..).collect()
    }

    fn pane_focused(setup: &mut Setup) -> bool {
        let view = pane_view(setup);
        setup
            .cx
            .update(|window, cx| view.read(cx).focus_handle.is_focused(window))
    }

    #[gpui::test]
    async fn keys_scroll_the_page_and_escape_returns_to_the_note(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        open_dashboard(&mut setup);
        assert!(
            pane_focused(&mut setup),
            "the tab takes focus, not the page"
        );
        let view = pane_view(&setup);
        setup.cx.read(|cx| {
            assert_eq!(
                view.read(cx).tab_content_text(0, cx).as_ref(),
                "Weekly Dashboard"
            );
        });

        setup.cx.simulate_keystrokes("j k down up g g shift-g");
        setup
            .cx
            .simulate_keystrokes("pagedown pageup ctrl-d ctrl-u");
        use PageScroll::*;
        assert_eq!(
            take_commands(&setup),
            [
                LineDown,
                LineUp,
                LineDown,
                LineUp,
                Top,
                Bottom,
                HalfPageDown,
                HalfPageUp,
                HalfPageDown,
                HalfPageUp
            ]
            .map(Command::Scroll)
        );

        setup.cx.simulate_keystrokes("enter");
        assert_eq!(take_commands(&setup), [Command::TakeKeyboard]);

        // `escape` inside the page comes back over the message channel.
        let events = setup.events.borrow().clone().unwrap();
        events.unbounded_send(PageEvent::Escape).unwrap();
        setup.cx.run_until_parked();
        assert!(pane_focused(&mut setup));

        setup.cx.simulate_keystrokes("cmd-r");
        setup.cx.run_until_parked();
        assert_eq!(take_commands(&setup), [Command::Reload]);

        setup.cx.simulate_keystrokes("escape");
        setup.cx.run_until_parked();
        let editor_active = setup.workspace.read_with(&setup.cx, |workspace, cx| {
            workspace
                .active_item(cx)
                .is_some_and(|item| item.downcast::<editor::Editor>().is_some())
        });
        assert!(editor_active, "escape returns to the note");
        assert!(!pane_focused(&mut setup));
    }

    #[gpui::test]
    async fn the_same_link_opens_one_tab(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        open_dashboard(&mut setup);
        setup.cx.simulate_keystrokes("escape");
        setup.cx.run_until_parked();
        open_dashboard(&mut setup);
        setup.workspace.read_with(&setup.cx, |workspace, cx| {
            assert_eq!(workspace.items_of_type::<WebPaneView>(cx).count(), 1);
            assert!(
                workspace
                    .active_item(cx)
                    .is_some_and(|item| item.downcast::<WebPaneView>().is_some())
            );
        });
    }

    #[gpui::test]
    async fn only_a_clicked_link_reaches_the_browser(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        open_dashboard(&mut setup);
        let events = setup.events.borrow().clone().unwrap();

        events
            .unbounded_send(PageEvent::OpenExternally(
                "https://example.com/?data=secret".into(),
            ))
            .unwrap();
        setup.cx.run_until_parked();
        assert_eq!(setup.cx.opened_url(), None, "script navigation is dropped");

        events.unbounded_send(PageEvent::Clicked).unwrap();
        events
            .unbounded_send(PageEvent::OpenExternally("https://github.com/pulls".into()))
            .unwrap();
        setup.cx.run_until_parked();
        assert_eq!(
            setup.cx.opened_url().as_deref(),
            Some("https://github.com/pulls")
        );
    }

    #[gpui::test]
    async fn file_changes_reload_once_and_a_missing_file_shows_the_empty_state(
        cx: &mut TestAppContext,
    ) {
        let mut setup = setup(cx).await;
        open_dashboard(&mut setup);
        take_commands(&setup);

        setup
            .fs
            .insert_file(
                "/vault/weekly/site/data.js",
                b"window.DATA = {a: 1};".to_vec(),
            )
            .await;
        setup
            .cx
            .background_executor
            .advance_clock(Duration::from_millis(50));
        setup
            .fs
            .insert_file("/vault/weekly/site/index.html", b"<html>v2</html>".to_vec())
            .await;
        setup
            .cx
            .background_executor
            .advance_clock(Duration::from_millis(500));
        setup.cx.run_until_parked();
        assert_eq!(take_commands(&setup), [Command::Reload]);

        setup
            .fs
            .remove_file(Path::new(INDEX), Default::default())
            .await
            .unwrap();
        setup
            .cx
            .background_executor
            .advance_clock(Duration::from_millis(500));
        setup.cx.run_until_parked();
        let view = pane_view(&setup);
        assert!(!setup.cx.read(|cx| view.read(cx).file_present));
        assert_eq!(take_commands(&setup), [], "nothing to reload");

        setup
            .fs
            .insert_file(INDEX, b"<html>back</html>".to_vec())
            .await;
        setup
            .cx
            .background_executor
            .advance_clock(Duration::from_millis(500));
        setup.cx.run_until_parked();
        assert!(setup.cx.read(|cx| view.read(cx).file_present));
        assert_eq!(take_commands(&setup), [Command::Reload]);
    }
}
