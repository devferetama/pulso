//! macOS helpers: screens, overlay window, start at login, single instance.
use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSApplication, NSScreen, NSWindow, NSWindowCollectionBehavior};
use std::cell::RefCell;
use std::io::Write;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use tray_icon::menu::{ContextMenu, Menu};

/// Finds one of this app's windows by title. Main thread only.
fn own_window(title: &str) -> Option<Retained<NSWindow>> {
    let app = NSApplication::sharedApplication(MainThreadMarker::new()?);
    app.windows().iter().find(|w| w.title().to_string() == title)
}

/// Shows the widget on every Space, except over full-screen apps. Cheap to call repeatedly.
pub fn make_overlay(title: &str) {
    if let Some(w) = own_window(title) {
        let want = NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::IgnoresCycle;
        if w.collectionBehavior() != want {
            w.setCollectionBehavior(want);
        }
    }
}

/// Brings back a window that is minimized; otherwise does nothing.
pub fn unminimize(title: &str) {
    if let Some(w) = own_window(title)
        && w.isMiniaturized()
    {
        w.deminiaturize(None);
    }
}

/// Nothing to do: the window is created with its content under a transparent title bar.
pub fn embed_title_bar(_: &str) {}

/// Opens the menu at the pointer.
pub fn show_menu(menu: &Menu, titles: &[&'static str]) {
    thread_local!(static OPEN: RefCell<Option<Menu>> = const { RefCell::new(None) });
    OPEN.with(|m| *m.borrow_mut() = Some(menu.clone()));
    let titles = titles.to_vec();
    // The menu runs its own event loop, which winit does not allow inside one of its events.
    DispatchQueue::main().exec_async(move || {
        let Some(menu) = OPEN.with(|m| m.borrow_mut().take()) else { return };
        if let Some(view) = titles.iter().find_map(|t| own_window(t)).and_then(|w| w.contentView()) {
            // SAFETY: the view is retained until the menu closes and this is the main thread.
            unsafe { menu.show_context_menu_for_nsview(Retained::as_ptr(&view) as *const _, None) };
        }
    });
}

/// Frames as (left, top, right, bottom), in points from the top left of the main screen.
fn screens(usable: bool) -> Vec<[f64; 4]> {
    let Some(mtm) = MainThreadMarker::new() else { return Vec::new() };
    let all = NSScreen::screens(mtm);
    // AppKit measures upwards from the bottom of the first screen.
    let Some(height) = all.iter().next().map(|s| s.frame().size.height) else { return Vec::new() };
    all.iter()
        .map(|s| {
            let r = if usable { s.visibleFrame() } else { s.frame() };
            let top = height - r.origin.y - r.size.height;
            [r.origin.x, top, r.origin.x + r.size.width, top + r.size.height]
        })
        .collect()
}

pub fn monitor_at(x: i32, y: i32) -> Option<isize> {
    let (x, y) = (x as f64, y as f64);
    screens(false).iter().position(|r| x >= r[0] && x < r[2] && y >= r[1] && y < r[3]).map(|i| i as isize)
}

/// Main screen without the menu bar and the Dock. Already in points, so the scale is 1.
pub fn work_area() -> ([i32; 4], f32) {
    (screens(true).first().map_or([0, 0, 1280, 720], |r| r.map(|v| v as i32)), 1.0)
}

/// Full-screen apps live in their own Space, where the widget is not shown.
pub fn fullscreen_monitor() -> Option<isize> {
    None
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

const AGENT: &str = "cl.feretama.pulso";

fn agent_path() -> Option<PathBuf> {
    Some(home()?.join("Library/LaunchAgents").join(format!("{AGENT}.plist")))
}

pub fn autostart() -> bool {
    agent_path().is_some_and(|p| p.exists())
}

/// Takes effect at the next login.
pub fn set_autostart(on: bool) -> bool {
    let Some(path) = agent_path() else { return false };
    if !on {
        return std::fs::remove_file(path).is_ok();
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    let exe = exe.display().to_string().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>{AGENT}</string>
    <key>ProgramArguments</key>
    <array><string>{exe}</string><string>--segundo-plano</string></array>
    <key>RunAtLoad</key><true/>
    <key>ProcessType</key><string>Interactive</string>
</dict>
</plist>
"#
    );
    path.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok()) && std::fs::write(path, plist).is_ok()
}

/// Ends every process in the list; returns how many could not be ended.
pub fn kill(pids: &[u32]) -> usize {
    // SAFETY: kill has no memory requirements; a pid that no longer exists only fails.
    pids.iter().filter(|&&pid| pid <= 1 || unsafe { libc::kill(pid as i32, libc::SIGKILL) } != 0).count()
}

/// Returns false when another copy is running, after asking it to show its panel.
/// Otherwise `on_open` runs each time a later copy is launched.
pub fn single_instance(on_open: impl Fn() + Send + 'static) -> bool {
    let Some(dir) = home().map(|h| h.join("Library/Application Support/Pulso")) else { return true };
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("pulso.sock");
    if let Ok(mut other) = UnixStream::connect(&path) {
        let _ = other.write_all(b"open");
        return false;
    }
    // Nobody answers: any socket file left there is from a copy that has ended.
    let _ = std::fs::remove_file(&path);
    if let Ok(listener) = UnixListener::bind(&path) {
        std::thread::spawn(move || {
            for _ in listener.incoming().flatten() {
                on_open();
            }
        });
    }
    true
}
