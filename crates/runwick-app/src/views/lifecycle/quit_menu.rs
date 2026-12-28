//! The application menu at the top of the screen. AppKit handles ⌘Q before egui: the menu and the
//! key request the same quit. `설정…` (⌘,) is added to the menu.
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::AnyObject, sel,
};
use objc2_app_kit::{NSApplication, NSMenuItem};
use objc2_foundation::{NSObject, ns_string};
use std::cell::{Cell, OnceCell};

struct Requests {
    context: egui::Context,
    pending: Cell<Picked>,
}

/// What was chosen in the menu since the last frame.
#[derive(Clone, Copy, Default)]
pub(super) struct Picked {
    pub quit: bool,
    pub settings: bool,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RunwickQuitMenuTarget"]
    #[ivars = Requests]
    struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(requestRunwickQuit:))]
        fn request_quit(&self, _sender: &AnyObject) {
            self.pick(|p| p.quit = true);
        }

        #[unsafe(method(openRunwickSettings:))]
        fn open_settings(&self, _sender: &AnyObject) {
            self.pick(|p| p.settings = true);
        }
    }
);

impl MenuTarget {
    fn pick(&self, change: impl FnOnce(&mut Picked)) {
        let mut picked = self.ivars().pending.get();
        change(&mut picked);
        self.ivars().pending.set(picked);
        self.ivars().context.request_repaint();
    }
}

// NSMenuItem holds a weak reference to its target.
thread_local! {
    static TARGET: OnceCell<Retained<MenuTarget>> = const { OnceCell::new() };
}

pub(super) fn take(ctx: &egui::Context) -> Picked {
    TARGET.with(|slot| {
        if let Some(target) = slot.get() {
            return target.ivars().pending.take();
        }
        let Some(main) = MainThreadMarker::new() else { return Picked::default() };
        let app = NSApplication::sharedApplication(main);
        let Some(menu) = app.mainMenu().and_then(|m| m.itemAtIndex(0)).and_then(|i| i.submenu()) else {
            return Picked::default();
        };
        for i in 0..menu.numberOfItems() {
            if let Some(item) = menu.itemAtIndex(i)
                && item.action() == Some(sel!(terminate:))
            {
                let target = MenuTarget::alloc(main)
                    .set_ivars(Requests { context: ctx.clone(), pending: Cell::new(Picked::default()) });
                // SAFETY: initialize our NSObject subclass, keep it alive, and install its one-argument action.
                unsafe {
                    let target = slot.get_or_init(|| msg_send![super(target), init]);
                    item.setTarget(Some(target));
                    item.setAction(Some(sel!(requestRunwickQuit:)));
                    // Below `Runwick에 관하여`, where Mac apps have it.
                    let settings = NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(main),
                        ns_string!("설정…"),
                        Some(sel!(openRunwickSettings:)),
                        ns_string!(","),
                    );
                    settings.setTarget(Some(target));
                    menu.insertItem_atIndex(&NSMenuItem::separatorItem(main), 1);
                    menu.insertItem_atIndex(&settings, 2);
                }
                break;
            }
        }
        Picked::default()
    })
}
