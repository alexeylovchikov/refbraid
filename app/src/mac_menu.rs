//! macOS: the main menus in the menu bar of the system, and the window's own buttons (close,
//! minimise, zoom) inside the program's title bar.

use crate::i18n::tr;
use crate::menus::{Cmd, Line, Node};
use eframe::egui::{self, Key};
use objc2::rc::Retained;
use objc2::runtime::Sel;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSApplication, NSControlStateValueOff, NSControlStateValueOn, NSEvent, NSEventModifierFlags, NSMenu, NSMenuDelegate, NSMenuItem, NSToolbar, NSWindow, NSWindowButton, NSWindowStyleMask, NSWindowToolbarStyle};
use objc2_foundation::{NSObject, NSObjectProtocol, NSString};
use std::cell::{Cell, RefCell};

struct State {
    ctx: egui::Context,
    /// Every command a line was made for; the tag of the line is its place here. Nothing is
    /// taken out, so a click always finds the command its line was shown with.
    cmds: RefCell<Vec<Cmd>>,
    chosen: RefCell<Vec<Cmd>>,
    /// How many menus are open: they are not changed under the mouse.
    open: Cell<usize>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RefBraidMenuTarget"]
    #[ivars = State]
    struct Target;

    unsafe impl NSObjectProtocol for Target {}

    unsafe impl NSMenuDelegate for Target {
        #[unsafe(method(menuWillOpen:))]
        fn will_open(&self, _menu: &NSMenu) {
            let s = self.ivars();
            s.open.set(s.open.get() + 1);
        }

        #[unsafe(method(menuDidClose:))]
        fn did_close(&self, _menu: &NSMenu) {
            let s = self.ivars();
            s.open.set(s.open.get().saturating_sub(1));
            s.ctx.request_repaint();
        }
    }

    impl Target {
        #[unsafe(method(refbraidChosen:))]
        fn line_chosen(&self, item: &NSMenuItem) {
            let s = self.ivars();
            if let Some(cmd) = s.cmds.borrow().get(item.tag() as usize) {
                s.chosen.borrow_mut().push(cmd.clone());
            }
            // A window in the Dock is not drawn, and what was chosen is done while drawing.
            for w in NSApplication::sharedApplication(self.mtm()).windows().iter() {
                if w.isMiniaturized() {
                    w.deminiaturize(None);
                }
            }
            s.ctx.request_repaint();
        }
    }
);

define_class!(
    /// The menu bar. The menus only show their shortcuts: a key press goes on to the window,
    /// where the keymap decides what it means (⌘Z in a text field undoes the typing, not the
    /// last commit). Only the keys of the program's own menu (Settings, Hide, Quit) work here.
    #[unsafe(super(NSMenu))]
    #[thread_kind = MainThreadOnly]
    #[name = "RefBraidMenuBar"]
    struct Bar;

    impl Bar {
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key(&self, event: &NSEvent) -> bool {
            self.itemAtIndex(0).and_then(|i| i.submenu()).is_some_and(|m| m.performKeyEquivalent(event))
        }
    }
);

thread_local! {
    static TARGET: RefCell<Option<Retained<Target>>> = const { RefCell::new(None) };
    static SHOWN: RefCell<Option<(Vec<Node>, Line)>> = const { RefCell::new(None) };
}

fn target(mtm: MainThreadMarker, ctx: &egui::Context) -> Retained<Target> {
    TARGET.with_borrow_mut(|t| {
        t.get_or_insert_with(|| {
            let state = State { ctx: ctx.clone(), cmds: Default::default(), chosen: Default::default(), open: Cell::new(0) };
            let this = Target::alloc(mtm).set_ivars(state);
            unsafe { msg_send![super(this), init] }
        })
        .clone()
    })
}

/// Show these menus in the menu bar (when they are not there already) and return what was
/// chosen in them since the last call. `settings` is the line of the program's own menu.
pub fn sync(ctx: &egui::Context, nodes: Vec<Node>, settings: Line) -> Vec<Cmd> {
    let Some(mtm) = MainThreadMarker::new() else { return vec![] };
    let t = target(mtm, ctx);
    let new = (nodes, settings);
    if t.ivars().open.get() == 0 && SHOWN.with_borrow(|s| s.as_ref() != Some(&new)) {
        build(mtm, &t, &new.0, &new.1);
        SHOWN.set(Some(new));
    }
    t.ivars().chosen.take()
}

fn build(mtm: MainThreadMarker, t: &Target, nodes: &[Node], settings: &Line) {
    let app = NSApplication::sharedApplication(mtm);
    let bar: Retained<Bar> = unsafe { msg_send![super(Bar::alloc(mtm).set_ivars(())), init] };
    let own = NSMenu::new(mtm);
    let system = |title: &str, action: Sel, key: &str, option: bool| {
        let item = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &NSString::from_str(title), Some(action), &NSString::from_str(key)) };
        if option {
            item.setKeyEquivalentModifierMask(NSEventModifierFlags::Command | NSEventModifierFlags::Option);
        }
        item
    };
    let plain = |title: &str, cmd: Cmd, key: &str| Line { title: title.to_string(), key: key.to_string(), cmd, enabled: true, check: None, tip: String::new() };
    // The keys of this menu work from it. Those of a line that can't be chosen now are left
    // out, so that they reach the window (Settings → Keymap reads the keys pressed).
    let settings = Line { key: if settings.enabled { settings.key.clone() } else { String::new() }, ..settings.clone() };
    let about = Line { enabled: settings.enabled, ..plain(tr("About RefBraid"), Cmd::About, "") };
    own.setAutoenablesItems(false);
    own.addItem(&line_item(mtm, t, &about));
    own.addItem(&NSMenuItem::separatorItem(mtm));
    own.addItem(&line_item(mtm, t, &settings));
    own.addItem(&NSMenuItem::separatorItem(mtm));
    let services = NSMenu::new(mtm);
    let item = NSMenuItem::new(mtm);
    item.setTitle(&NSString::from_str(tr("Services")));
    item.setSubmenu(Some(&services));
    own.addItem(&item);
    own.addItem(&NSMenuItem::separatorItem(mtm));
    own.addItem(&system(tr("Hide RefBraid"), sel!(hide:), "h", false));
    own.addItem(&system(tr("Hide Others"), sel!(hideOtherApplications:), "h", true));
    own.addItem(&system(tr("Show All"), sel!(unhideAllApplications:), "", false));
    own.addItem(&NSMenuItem::separatorItem(mtm));
    // Not `terminate:`, which ends the program without asking about files not saved.
    own.addItem(&line_item(mtm, t, &plain(tr("Quit RefBraid"), Cmd::Exit, "Ctrl+Q")));
    let item = NSMenuItem::new(mtm);
    item.setSubmenu(Some(&own));
    bar.addItem(&item);
    for n in nodes {
        bar.addItem(&node_item(mtm, t, n));
    }
    app.setServicesMenu(Some(&services));
    app.setMainMenu(Some(&bar));
}

fn node_item(mtm: MainThreadMarker, t: &Target, n: &Node) -> Retained<NSMenuItem> {
    match n {
        Node::Separator => NSMenuItem::separatorItem(mtm),
        Node::Line(l) => line_item(mtm, t, l),
        Node::Menu { title, enabled, nodes } => submenu(mtm, t, title, *enabled, nodes),
        Node::Recent { title, repos } => {
            let lines: Vec<Node> = repos.iter().map(|r| {
                let name = r.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                let folder = r.parent().map(|p| p.display().to_string()).unwrap_or_default();
                Node::Line(Line { title: format!("{name} — {folder}"), key: String::new(), cmd: Cmd::OpenRecent(r.clone()), enabled: true, check: None, tip: r.display().to_string() })
            }).collect();
            submenu(mtm, t, title, !lines.is_empty(), &lines)
        }
    }
}

fn submenu(mtm: MainThreadMarker, t: &Target, title: &str, enabled: bool, nodes: &[Node]) -> Retained<NSMenuItem> {
    let title = NSString::from_str(title);
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &title);
    menu.setAutoenablesItems(false);
    menu.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(t)));
    for n in nodes {
        menu.addItem(&node_item(mtm, t, n));
    }
    let item = NSMenuItem::new(mtm);
    item.setTitle(&title);
    item.setEnabled(enabled);
    item.setSubmenu(Some(&menu));
    item
}

fn line_item(mtm: MainThreadMarker, t: &Target, l: &Line) -> Retained<NSMenuItem> {
    let (key, mods) = key_equivalent(&l.key).unwrap_or((String::new(), NSEventModifierFlags::empty()));
    let item = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &NSString::from_str(&l.title), Some(sel!(refbraidChosen:)), &NSString::from_str(&key)) };
    item.setKeyEquivalentModifierMask(mods);
    unsafe { item.setTarget(Some(t)) };
    let mut cmds = t.ivars().cmds.borrow_mut();
    let tag = cmds.iter().position(|c| *c == l.cmd).unwrap_or_else(|| {
        cmds.push(l.cmd.clone());
        cmds.len() - 1
    });
    item.setTag(tag as isize);
    item.setEnabled(l.enabled);
    if let Some(on) = l.check {
        item.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
    }
    if !l.tip.is_empty() {
        item.setToolTip(Some(&NSString::from_str(&l.tip)));
    }
    item
}

/// A shortcut of the keymap as a menu line of macOS has it; None for a key it can't show.
fn key_equivalent(key: &str) -> Option<(String, NSEventModifierFlags)> {
    let s = crate::keymap::parse(key)?;
    let name = s.logical_key.name();
    let c = match s.logical_key {
        // The codes of the function and arrow keys in AppKit (NSF1FunctionKey and so on).
        Key::ArrowUp => '\u{F700}',
        Key::ArrowDown => '\u{F701}',
        Key::ArrowLeft => '\u{F702}',
        Key::ArrowRight => '\u{F703}',
        Key::Delete => '\u{F728}',
        Key::Home => '\u{F729}',
        Key::End => '\u{F72B}',
        Key::PageUp => '\u{F72C}',
        Key::PageDown => '\u{F72D}',
        Key::Tab => '\t',
        Key::Enter => '\r',
        Key::Escape => '\u{1B}',
        Key::Space => ' ',
        Key::Backspace => '\u{8}',
        k => match name.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
            Some(n) => char::from_u32(0xF703 + n)?,
            None => {
                let mut c = k.symbol_or_name().chars();
                c.next().filter(|_| c.next().is_none())?.to_ascii_lowercase()
            }
        },
    };
    let m = s.modifiers;
    let mut flags = NSEventModifierFlags::empty();
    for (on, flag) in [(m.command, NSEventModifierFlags::Command), (m.ctrl, NSEventModifierFlags::Control), (m.alt, NSEventModifierFlags::Option), (m.shift, NSEventModifierFlags::Shift)] {
        if on {
            flags |= flag;
        }
    }
    Some((c.to_string(), flags))
}

/// The program's window: the only one whose content reaches under its title bar.
fn window(mtm: MainThreadMarker) -> Option<Retained<NSWindow>> {
    NSApplication::sharedApplication(mtm).windows().iter().find(|w| w.styleMask().contains(NSWindowStyleMask::FullSizeContentView))
}

/// Where the window's buttons end, in points of the screen from the left edge of the window.
/// They stand in the program's title bar; an empty toolbar makes the system's (transparent)
/// title bar as high as ours, which puts them in the middle of it. In full screen the system
/// takes the buttons away: None.
pub fn window_buttons_end(fullscreen: bool) -> Option<f32> {
    const USUAL: f32 = 78.0;
    // Drawn without a window (tests, the picture made in memory).
    let Some((mtm, w)) = MainThreadMarker::new().and_then(|m| Some((m, window(m)?))) else { return Some(USUAL) };
    let bar = w.toolbar().unwrap_or_else(|| {
        let bar = NSToolbar::new(mtm);
        w.setToolbarStyle(NSWindowToolbarStyle::UnifiedCompact);
        w.setToolbar(Some(&bar));
        bar
    });
    // In full screen it would be an empty strip over the program.
    if bar.isVisible() == fullscreen {
        bar.setVisible(!fullscreen);
    }
    if fullscreen {
        return None;
    }
    let zoom = w.standardWindowButton(NSWindowButton::ZoomButton)?;
    let r = zoom.convertRect_toView(zoom.bounds(), None);
    Some((r.origin.x + r.size.width) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_as_menu_lines_have_them() {
        let cmd = NSEventModifierFlags::Command;
        assert_eq!(key_equivalent("Ctrl+K"), Some(("k".into(), cmd)));
        assert_eq!(key_equivalent("Ctrl+Shift+K"), Some(("k".into(), cmd | NSEventModifierFlags::Shift)));
        assert_eq!(key_equivalent("Alt+1"), Some(("1".into(), NSEventModifierFlags::Option)));
        assert_eq!(key_equivalent("F5"), Some(("\u{F708}".into(), NSEventModifierFlags::empty())));
        assert_eq!(key_equivalent("Ctrl+Tab"), Some(("\t".into(), NSEventModifierFlags::Control)));
        assert_eq!(key_equivalent(""), None);
    }
}
