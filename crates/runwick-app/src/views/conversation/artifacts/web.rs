//! An opt-in, ephemeral WebKit preview for a web server on this computer.
use block2::{DynBlock, RcBlock};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::ProtocolObject,
};
use objc2_app_kit::{NSApplication, NSBackingStoreType, NSWindow, NSWindowDelegate, NSWindowStyleMask};
use objc2_foundation::{
    NSError, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL, NSURLRequest,
};
use objc2_web_kit::{
    WKContentRuleList, WKContentRuleListStore, WKNavigation, WKNavigationAction, WKNavigationActionPolicy,
    WKNavigationDelegate, WKWebView, WKWebViewConfiguration, WKWebsiteDataStore,
};
use std::cell::RefCell;
use url::Url;

struct Owner {
    origin: url::Origin,
    previous: Option<Retained<NSWindow>>,
    context: egui::Context,
    input: egui::Id,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RunwickLocalPreviewDelegate"]
    #[ivars = Owner]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}
    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _: &NSNotification) {
            // Keep the delegate (and its window) alive through this callback, including the
            // focus transfer; AppKit stores both delegates weakly.
            let preview = PREVIEW.with_borrow_mut(Option::take);
            if let Some(p) = &preview {
                unsafe {
                    p.view.stopLoading();
                }
                p.window.setContentView(None);
            }
            if let Some(previous) = &self.ivars().previous
                && previous.isVisible()
            {
                previous.makeKeyAndOrderFront(None);
                let owner = self.ivars();
                if owner.context.read_response(owner.input).is_some() {
                    owner.context.memory_mut(|m| m.request_focus(owner.input));
                    owner.context.request_repaint();
                }
            }
        }
    }
    unsafe impl WKNavigationDelegate for Delegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        unsafe fn decide_navigation(
            &self,
            _: &WKWebView,
            action: &WKNavigationAction,
            decision: &DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            let url = unsafe { action.request() }
                .URL()
                .and_then(|u| u.absoluteString())
                .and_then(|s| super::http_url(&s.to_string()));
            let allow = url.is_some_and(|u| u.origin() == self.ivars().origin);
            decision.call((if allow { WKNavigationActionPolicy::Allow } else { WKNavigationActionPolicy::Cancel },));
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        unsafe fn load_failed(&self, view: &WKWebView, _: Option<&WKNavigation>, _: &NSError) {
            if let Some(window) = view.window() {
                window.setTitle(&NSString::from_str("웹 미리보기 · 로컬 서버에 연결할 수 없어요"));
            }
        }
    }
);

struct Preview {
    window: Retained<NSWindow>,
    view: Retained<WKWebView>,
    // Both native delegate properties are weak.
    _delegate: Retained<Delegate>,
}

thread_local! {
    static PREVIEW: RefCell<Option<Preview>> = const { RefCell::new(None) };
}

/// The page can load its own assets and dev-server socket. External resources and redirects
/// cannot turn a local artifact into a general-purpose browser.
fn rules(url: &Url) -> String {
    let origin = url.origin().ascii_serialization();
    let escaped = origin.replace('.', "\\.").replace('[', "\\[").replace(']', "\\]");
    let socket = escaped.replacen("http", "ws", 1);
    serde_json::json!([
        {"trigger":{"url-filter":".*"},"action":{"type":"block"}},
        {"trigger":{"url-filter":format!("^{escaped}/")},"action":{"type":"ignore-previous-rules"}},
        {"trigger":{"url-filter":format!("^{socket}/")},"action":{"type":"ignore-previous-rules"}},
        {"trigger":{"url-filter":"^data:"},"action":{"type":"ignore-previous-rules"}},
        {"trigger":{"url-filter":"^blob:"},"action":{"type":"ignore-previous-rules"}}
    ])
    .to_string()
}

pub(super) fn open(url: &Url, context: &egui::Context, input: egui::Id) -> Result<(), &'static str> {
    if !super::loopback(url) || !matches!(url.scheme(), "http" | "https") {
        return Err("이 컴퓨터의 웹 서버 주소가 필요해요");
    }
    let mtm = MainThreadMarker::new().ok_or("미리보기 창을 열 수 없어요")?;
    let address = NSURL::URLWithString(&NSString::from_str(url.as_str())).ok_or("웹 주소를 읽을 수 없어요")?;
    let request = NSURLRequest::requestWithURL(&address);
    let app = NSApplication::sharedApplication(mtm);
    let previous = PREVIEW.with_borrow(|p| p.as_ref().map(|p| p.window.clone()));
    if let Some(old) = previous {
        old.close();
    }
    let ivars = Owner { origin: url.origin(), previous: app.keyWindow(), context: context.clone(), input };
    // SAFETY: all AppKit/WebKit objects live on the main thread. There is no native message
    // handler, injected script, persistent data store or file-access grant.
    unsafe {
        let delegate: Retained<Delegate> = msg_send![super(Delegate::alloc(mtm).set_ivars(ivars)), init];
        let store =
            WKContentRuleListStore::defaultStore(mtm).ok_or("웹 미리보기의 네트워크 범위를 설정할 수 없어요")?;
        let frame = NSRect::new(NSPoint::new(0., 0.), NSSize::new(920., 640.));
        let window = NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Resizable
                | NSWindowStyleMask::Miniaturizable,
            NSBackingStoreType::Buffered,
            false,
        );
        window.setReleasedWhenClosed(false);
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        let config = WKWebViewConfiguration::new(mtm);
        config.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(mtm));
        let controller = config.userContentController();
        let view = WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &config);
        view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        window.setContentView(Some(&view));
        window.setTitle(&NSString::from_str(&format!("웹 미리보기 · {url}")));
        window.center();
        window.makeKeyAndOrderFront(None);
        PREVIEW.with_borrow_mut(|s| {
            *s = Some(Preview { window: window.clone(), view: view.clone(), _delegate: delegate })
        });
        let done = RcBlock::new(move |list: *mut WKContentRuleList, _error: *mut NSError| {
            if !window.isVisible() {
                return;
            }
            if let Some(list) = list.as_ref() {
                controller.addContentRuleList(list);
                view.loadRequest(&request);
            } else {
                window.setTitle(&NSString::from_str("웹 미리보기 · 네트워크 범위를 설정할 수 없어요"));
            }
        });
        store.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(
            Some(&NSString::from_str("RunwickLocalPreview")),
            Some(&NSString::from_str(&rules(url))),
            Some(&done),
        );
    }
    Ok(())
}
