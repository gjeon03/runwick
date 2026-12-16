//! AppKit handles ⌘Q before egui. Let the menu and the key request the same quit.
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::AnyObject, sel,
};
use objc2_app_kit::NSApplication;
use objc2_foundation::NSObject;
use std::cell::{Cell, OnceCell};

struct QuitRequest {
    context: egui::Context,
    pending: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RunwickQuitMenuTarget"]
    #[ivars = QuitRequest]
    struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(requestRunwickQuit:))]
        fn request_quit(&self, _sender: &AnyObject) {
            self.ivars().pending.set(true);
            self.ivars().context.request_repaint();
        }
    }
);

// NSMenuItem holds a weak reference to its target.
thread_local! {
    static TARGET: OnceCell<Retained<MenuTarget>> = const { OnceCell::new() };
}

pub(super) fn take(ctx: &egui::Context) -> bool {
    TARGET.with(|slot| {
        if let Some(target) = slot.get() {
            return target.ivars().pending.take();
        }
        let Some(main) = MainThreadMarker::new() else { return false };
        let app = NSApplication::sharedApplication(main);
        let Some(menu) = app.mainMenu().and_then(|m| m.itemAtIndex(0)).and_then(|i| i.submenu()) else {
            return false;
        };
        for i in 0..menu.numberOfItems() {
            if let Some(item) = menu.itemAtIndex(i)
                && item.action() == Some(sel!(terminate:))
            {
                let target =
                    MenuTarget::alloc(main).set_ivars(QuitRequest { context: ctx.clone(), pending: Cell::new(false) });
                // SAFETY: initialize our NSObject subclass, keep it alive, and install its one-argument action.
                unsafe {
                    let target = slot.get_or_init(|| msg_send![super(target), init]);
                    item.setTarget(Some(target));
                    item.setAction(Some(sel!(requestRunwickQuit:)));
                }
                break;
            }
        }
        false
    })
}
