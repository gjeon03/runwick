//! The key that ends a Korean syllable (`.`, `,`, `?`, a digit, ⌘V) also has to do its work.
//!
//! The input method first puts in the syllable, then clears its marked text, and then puts in the
//! character of the key, all during one `keyDown:`. winit 0.30 only takes text while there is
//! marked text, and does not report the key either because it ended a composition, so the
//! character was lost and had to be typed twice (rust-windowing/winit#4478). Here such text is
//! marked first, and winit then takes it like any other text of the input method.
//!
//! A ⌘ shortcut has no text: the input method only puts in the syllable, and winit reports no key
//! (rust-windowing/winit#4906). The key is handled once more, now that nothing is composed.
//!
//! A space after `가.` came twice: the input method marks it, puts it in and clears the mark, and
//! the clearing makes winit forget that the key was already taken (rust-windowing/winit#4941). The
//! clearing is left out; winit clears the mark itself after text was put in.

use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{msg_send, sel};
use objc2_foundation::{NSAttributedString, NSNotFound, NSRange, NSString};
use std::cell::Cell;
use std::sync::OnceLock;

type KeyDown = unsafe extern "C-unwind" fn(&AnyObject, Sel, &AnyObject);
type DoCommand = unsafe extern "C-unwind" fn(&AnyObject, Sel, Sel);
type SetMarkedText = unsafe extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, NSRange, NSRange);
type Unmark = unsafe extern "C-unwind" fn(&AnyObject, Sel);
type InsertText = unsafe extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, NSRange);

static KEY_DOWN: OnceLock<KeyDown> = OnceLock::new();
static DO_COMMAND: OnceLock<DoCommand> = OnceLock::new();
static INSERT_TEXT: OnceLock<InsertText> = OnceLock::new();
static SET_MARKED_TEXT: OnceLock<SetMarkedText> = OnceLock::new();
static UNMARK: OnceLock<Unmark> = OnceLock::new();

thread_local! {
    /// The key being handled was pressed while a syllable was composed.
    static ENDS_SYLLABLE: Cell<bool> = const { Cell::new(false) };
    /// The input method left the key to the window, which winit reports.
    static LEFT: Cell<bool> = const { Cell::new(false) };
    /// The key being handled was pressed while nothing was composed, and its text was put in.
    static TAKEN: Cell<bool> = const { Cell::new(false) };
    static IN_KEY: Cell<bool> = const { Cell::new(false) };
}

/// `NSEventModifierFlagCommand`.
const COMMAND: usize = 1 << 20;

/// Wrap five methods of winit's view. Once per process; without that view nothing changes.
pub fn install() {
    if let Some(class) = AnyClass::get(c"WinitView") {
        wrap(class);
    }
}

fn wrap(class: &AnyClass) {
    let method = |sel| class.instance_method(sel);
    let (Some(key), Some(insert), Some(command), Some(mark), Some(unmark_text)) = (
        method(sel!(keyDown:)),
        method(sel!(insertText:replacementRange:)),
        method(sel!(doCommandBySelector:)),
        method(sel!(setMarkedText:selectedRange:replacementRange:)),
        method(sel!(unmarkText)),
    ) else {
        return;
    };
    if KEY_DOWN.get().is_some() {
        return;
    }
    // SAFETY: the methods have these signatures in AppKit (NSResponder, NSTextInputClient), and
    // the replacements have the same ones. The originals are stored before they can be needed.
    unsafe {
        let _ = KEY_DOWN.set(std::mem::transmute::<Imp, KeyDown>(key.implementation()));
        let _ = INSERT_TEXT.set(std::mem::transmute::<Imp, InsertText>(insert.implementation()));
        let _ = DO_COMMAND.set(std::mem::transmute::<Imp, DoCommand>(command.implementation()));
        let _ = SET_MARKED_TEXT.set(std::mem::transmute::<Imp, SetMarkedText>(mark.implementation()));
        let _ = UNMARK.set(std::mem::transmute::<Imp, Unmark>(unmark_text.implementation()));
        mark.set_implementation(std::mem::transmute::<SetMarkedText, Imp>(set_marked_text));
        unmark_text.set_implementation(std::mem::transmute::<Unmark, Imp>(unmark));
        key.set_implementation(std::mem::transmute::<KeyDown, Imp>(key_down));
        command.set_implementation(std::mem::transmute::<DoCommand, Imp>(do_command));
        insert.set_implementation(std::mem::transmute::<InsertText, Imp>(insert_text));
    }
}

fn has_marked_text(view: &AnyObject) -> bool {
    // SAFETY: a method of NSTextInputClient without arguments that returns BOOL.
    unsafe { msg_send![view, hasMarkedText] }
}

unsafe extern "C-unwind" fn key_down(view: &AnyObject, cmd: Sel, event: &AnyObject) {
    let Some(original) = KEY_DOWN.get() else { return };
    let composing = has_marked_text(view);
    let before = ENDS_SYLLABLE.replace(composing);
    LEFT.set(false);
    TAKEN.set(false);
    let nested = IN_KEY.replace(true);
    // SAFETY: the arguments AppKit gave for this method.
    unsafe { original(view, cmd, event) };
    IN_KEY.set(nested);
    TAKEN.set(false);
    ENDS_SYLLABLE.set(before);
    // SAFETY: a method of NSEvent without arguments that returns the flags as an unsigned integer.
    let flags: usize = unsafe { msg_send![event, modifierFlags] };
    if composing && flags & COMMAND != 0 && !LEFT.get() && !has_marked_text(view) {
        // SAFETY: as above.
        unsafe { original(view, cmd, event) };
    }
}

unsafe extern "C-unwind" fn do_command(view: &AnyObject, cmd: Sel, command: Sel) {
    LEFT.set(true);
    if let Some(original) = DO_COMMAND.get() {
        // SAFETY: the arguments AppKit gave for this method.
        unsafe { original(view, cmd, command) };
    }
}

unsafe extern "C-unwind" fn set_marked_text(view: &AnyObject, cmd: Sel, text: &AnyObject, at: NSRange, range: NSRange) {
    if TAKEN.get() && is_empty(text) {
        return;
    }
    if let Some(original) = SET_MARKED_TEXT.get() {
        // SAFETY: the arguments AppKit gave for this method.
        unsafe { original(view, cmd, text, at, range) };
    }
}

unsafe extern "C-unwind" fn unmark(view: &AnyObject, cmd: Sel) {
    if TAKEN.get() {
        return;
    }
    if let Some(original) = UNMARK.get() {
        // SAFETY: the arguments AppKit gave for this method.
        unsafe { original(view, cmd) };
    }
}

unsafe extern "C-unwind" fn insert_text(view: &AnyObject, cmd: Sel, string: &AnyObject, range: NSRange) {
    if ENDS_SYLLABLE.get() && !has_marked_text(view) {
        let len = typed_len(string);
        if len > 0 {
            let none = NSRange::new(NSNotFound as usize, 0);
            // SAFETY: a method of NSTextInputClient with its three arguments.
            let () = unsafe {
                msg_send![view, setMarkedText: string, selectedRange: NSRange::new(len, 0), replacementRange: none]
            };
        }
    }
    if IN_KEY.get() && !ENDS_SYLLABLE.get() && has_marked_text(view) && typed_len(string) > 0 {
        TAKEN.set(true);
    }
    if let Some(original) = INSERT_TEXT.get() {
        // SAFETY: the arguments AppKit gave for this method.
        unsafe { original(view, cmd, string, range) };
    }
}

fn text_of(string: &AnyObject) -> String {
    match string.downcast_ref::<NSAttributedString>() {
        Some(s) => s.string().to_string(),
        None => string.downcast_ref::<NSString>().map(ToString::to_string).unwrap_or_default(),
    }
}

fn is_empty(string: &AnyObject) -> bool {
    text_of(string).is_empty()
}

/// UTF-16 length of the text, 0 when it is no text to type (a control character).
fn typed_len(string: &AnyObject) -> usize {
    let text = text_of(string);
    if text.chars().next().is_none_or(char::is_control) { 0 } else { text.encode_utf16().count() }
}
