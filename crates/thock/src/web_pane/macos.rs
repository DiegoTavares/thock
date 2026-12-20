//! The web pane's page on macOS: a `WKWebView` built by wry as a child of the
//! GPUI window's view.

use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use block2::RcBlock;
use futures::{StreamExt as _, channel::mpsc};
use gpui::{App, Bounds, Pixels, Task, Window};
use objc2::{MainThreadMarker, rc::Retained, runtime::AnyObject};
use objc2_app_kit::{NSEvent, NSEventMask, NSEventType, NSView};
use util::ResultExt as _;
use wry::{
    NewWindowResponse, PageLoadEvent, Rect, RequestAsyncResponder, WebViewBuilder,
    WebViewExtMacOS as _,
    dpi::{LogicalPosition, LogicalSize},
};

use super::{Navigation, PageEvent, PageScroll, PageSetup, SCHEME, WebPage, navigation_policy};

/// The one script Thock adds to a page: `escape` hands the keyboard back
/// (§4.4).
const ESCAPE_SCRIPT: &str = r#"window.addEventListener("keydown", function (event) {
  if (event.key === "Escape") { window.ipc.postMessage("escape"); }
}, true);"#;

pub(super) fn build_page(
    setup: PageSetup,
    window: &mut Window,
    cx: &mut App,
) -> Result<Box<dyn WebPage>> {
    let PageSetup {
        fs,
        folder,
        file_name,
        events,
    } = setup;
    let (requests, mut incoming) = mpsc::unbounded::<(String, RequestAsyncResponder)>();
    let saved_scroll: Arc<Mutex<Option<f64>>> = Arc::default();
    let loaded: Rc<RefCell<Weak<wry::WebView>>> = Rc::default();

    let builder = WebViewBuilder::new()
        .with_url(super::page_url(&file_name))
        .with_visible(false)
        .with_devtools(false)
        .with_accept_first_mouse(true)
        .with_back_forward_navigation_gestures(false)
        .with_initialization_script(ESCAPE_SCRIPT)
        // WebKit asks on the main thread; the files are read and the answer
        // sent from a GPUI task, also on the main thread.
        .with_asynchronous_custom_protocol(SCHEME.to_string(), move |_, request, responder| {
            let path = request.uri().path().to_string();
            if requests.unbounded_send((path, responder)).is_err() {
                log::debug!("web pane closed before a request was served");
            }
        })
        .with_ipc_handler({
            let events = events.clone();
            move |request| {
                if request.body() == "escape" {
                    events.unbounded_send(PageEvent::Escape).log_err();
                }
            }
        })
        .with_navigation_handler({
            let events = events.clone();
            move |url| match navigation_policy(&url) {
                Navigation::Allow => true,
                Navigation::OpenExternally => {
                    events.unbounded_send(PageEvent::OpenExternally(url)).log_err();
                    false
                }
                Navigation::Drop => false,
            }
        })
        .with_new_window_req_handler({
            let events = events.clone();
            move |url, _| {
                if navigation_policy(&url) == Navigation::OpenExternally {
                    events.unbounded_send(PageEvent::OpenExternally(url)).log_err();
                }
                NewWindowResponse::Deny
            }
        })
        .with_on_page_load_handler({
            let saved_scroll = saved_scroll.clone();
            let loaded = loaded.clone();
            move |event, _| {
                if !matches!(event, PageLoadEvent::Finished) {
                    return;
                }
                let Some(scroll_y) = saved_scroll.lock().ok().and_then(|mut saved| saved.take())
                else {
                    return;
                };
                if let Some(webview) = loaded.borrow().upgrade() {
                    // Restored only when the document is still that tall (§4.5).
                    let script = format!(
                        "if (document.documentElement.scrollHeight - window.innerHeight >= {scroll_y}) {{ window.scrollTo(0, {scroll_y}); }}"
                    );
                    webview.evaluate_script(&script).log_err();
                }
            }
        });

    let webview = Rc::new(builder.build_as_child(&*window)?);
    loaded.replace(Rc::downgrade(&webview));

    let server = cx.spawn(async move |_| {
        while let Some((path, responder)) = incoming.next().await {
            responder.respond(super::serve(fs.as_ref(), &folder, &path).await);
        }
    });
    let clicks = watch_clicks(&webview, events);

    Ok(Box::new(MacPage {
        webview,
        saved_scroll,
        frame: Cell::new(None),
        _clicks: clicks,
        _server: server,
    }))
}

struct MacPage {
    webview: Rc<wry::WebView>,
    saved_scroll: Arc<Mutex<Option<f64>>>,
    /// Where the native view is now; `None` while hidden.
    frame: Cell<Option<Bounds<Pixels>>>,
    _clicks: Option<PageClicks>,
    _server: Task<()>,
}

impl Drop for MacPage {
    fn drop(&mut self) {
        self.set_frame(None);
    }
}

impl WebPage for MacPage {
    fn set_frame(&self, frame: Option<Bounds<Pixels>>) {
        if self.frame.get() == frame {
            return;
        }
        let Some(bounds) = frame else {
            self.release_keyboard();
            self.webview.set_visible(false).log_err();
            self.frame.set(None);
            return;
        };
        let rect = Rect {
            position: LogicalPosition::new(f64::from(bounds.origin.x), f64::from(bounds.origin.y))
                .into(),
            size: LogicalSize::new(f64::from(bounds.size.width), f64::from(bounds.size.height))
                .into(),
        };
        if self.webview.set_bounds(rect).log_err().is_none() {
            return;
        }
        if self.frame.get().is_none() {
            self.webview.set_visible(true).log_err();
        }
        self.frame.set(Some(bounds));
    }

    fn reload(&self) -> Result<()> {
        let saved_scroll = self.saved_scroll.clone();
        self.webview
            .evaluate_script_with_callback("window.scrollY", move |value| {
                if let Ok(mut saved) = saved_scroll.lock() {
                    *saved = value.trim().parse().ok();
                }
            })?;
        self.webview.reload()?;
        Ok(())
    }

    fn scroll(&self, scroll: PageScroll) -> Result<()> {
        self.webview.evaluate_script(scroll.script())?;
        Ok(())
    }

    fn take_keyboard(&self) -> Result<()> {
        self.webview.focus()?;
        Ok(())
    }

    /// Wry's `focus_parent` makes the GPUI view first responder
    /// unconditionally, so it is only called while the page has the keyboard.
    fn release_keyboard(&self) {
        let page = self.webview.webview();
        let has_keyboard = page
            .window()
            .and_then(|window| window.firstResponder())
            .is_some_and(|responder| {
                responder
                    .downcast_ref::<NSView>()
                    .is_some_and(|view| view.isDescendantOf(&page))
            });
        if has_keyboard {
            self.webview.focus_parent().log_err();
        }
    }
}

/// Watches clicks on the page, which AppKit sends to WebKit and never to
/// GPUI. Dropping it stops watching.
struct PageClicks {
    monitor: Retained<AnyObject>,
}

impl Drop for PageClicks {
    fn drop(&mut self) {
        // SAFETY: `monitor` was returned by `addLocalMonitorForEventsMatchingMask:handler:`.
        unsafe { NSEvent::removeMonitor(&self.monitor) };
    }
}

fn watch_clicks(
    webview: &wry::WebView,
    events: mpsc::UnboundedSender<PageEvent>,
) -> Option<PageClicks> {
    let page = webview.webview();
    let block = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
        // SAFETY: AppKit passes a valid event and runs local monitors on the main thread.
        let ns_event = unsafe { event.as_ref() };
        if clicked_page(&page, ns_event) {
            events.unbounded_send(PageEvent::Clicked).log_err();
        }
        event.as_ptr()
    });
    let mask = NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown;
    // SAFETY: the handler returns the event it was given, which AppKit keeps alive.
    let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &block) }?;
    Some(PageClicks { monitor })
}

fn clicked_page(page: &NSView, event: &NSEvent) -> bool {
    if !matches!(
        event.r#type(),
        NSEventType::LeftMouseDown | NSEventType::RightMouseDown
    ) {
        return false;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let Some(window) = event.window(mtm) else {
        return false;
    };
    if page.window().as_deref().map(|window| window as *const _) != Some(&*window as *const _) {
        return false;
    }
    let Some(content) = window.contentView() else {
        return false;
    };
    // `hitTest:` takes a point in the superview's coordinates, the window's
    // frame view.
    // SAFETY: runs on the main thread.
    let frame = unsafe { content.superview() };
    let location = event.locationInWindow();
    let point = frame.map_or(location, |frame| {
        frame.convertPoint_fromView(location, None)
    });
    content
        .hitTest(point)
        .is_some_and(|view| view.isDescendantOf(page))
}
