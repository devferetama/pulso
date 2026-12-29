//! Small Win32 helpers: taskbar placement, full-screen detection, autostart, single instance.
use crate::model::StripSide;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::{Duration, Instant};
use tray_icon::menu::{ContextMenu, Menu};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, PCWSTR, w};

/// Finds one of this process's own top-level windows by title.
pub fn own_window(title: &str) -> Option<HWND> {
    struct Search {
        title: Vec<u16>,
        found: Option<HWND>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, param: LPARAM) -> BOOL {
        // SAFETY: `param` is the `Search` below, alive for the whole EnumWindows call.
        unsafe {
            let search = &mut *(param.0 as *mut Search);
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == GetCurrentProcessId() {
                let mut buf = [0u16; 64];
                let n = GetWindowTextW(hwnd, &mut buf) as usize;
                if buf[..n] == search.title[..] {
                    search.found = Some(hwnd);
                    return false.into();
                }
            }
            true.into()
        }
    }
    let mut search = Search { title: title.encode_utf16().collect(), found: None };
    // EnumWindows reports an error when the callback stops it early; that is our success case.
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&mut search as *mut _ as isize));
    }
    search.found
}

fn rect_of(hwnd: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r).ok()? };
    Some(r)
}

/// The main taskbar first, then those of the other screens from left to right.
fn taskbars() -> Vec<HWND> {
    let Ok(main) = (unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) }) else { return Vec::new() };
    let mut others = Vec::new();
    let mut last = None;
    while let Ok(h) = unsafe { FindWindowExW(None, last, w!("Shell_SecondaryTrayWnd"), PCWSTR::null()) } {
        if others.contains(&h) || others.len() == 16 {
            break;
        }
        others.push(h);
        last = Some(h);
    }
    others.sort_by_key(|h| rect_of(*h).map_or(0, |r| r.left));
    others.insert(0, main);
    others
}

pub fn taskbar_count() -> usize {
    taskbars().len()
}

/// The taskbar of the chosen screen, or the main one while that screen is not connected.
fn taskbar(screen: usize) -> Option<HWND> {
    let bars = taskbars();
    bars.get(screen).or(bars.first()).copied()
}

const FRAME: u32 = WS_CAPTION.0 | WS_THICKFRAME.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0;
const OVERLAY_EX: u32 = WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0;

/// winit sets a framed style again on some events. This filters every style change, so an
/// overlay can never show a title bar, take the focus or appear in Alt+Tab.
unsafe extern "system" fn overlay_proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
    unsafe {
        match msg {
            WM_STYLECHANGING => {
                // SAFETY: for this message Windows passes a valid STYLESTRUCT.
                let style = &mut *(l.0 as *mut STYLESTRUCT);
                if w.0 as i32 == GWL_STYLE.0 {
                    style.styleNew = style.styleNew & !FRAME | WS_POPUP.0;
                } else {
                    style.styleNew |= OVERLAY_EX;
                }
                LRESULT(0)
            }
            // The move loop swallows the release; without it the button would seem held forever.
            WM_EXITSIZEMOVE => {
                let _ = PostMessageW(Some(h), WM_LBUTTONUP, WPARAM(0), LPARAM(0));
                DefSubclassProc(h, msg, w, l)
            }
            // The client area is the whole window: no leftover border line.
            WM_NCCALCSIZE if w.0 != 0 => LRESULT(0),
            WM_NCPAINT => LRESULT(0),
            // -1 tells the default handler not to draw a title bar.
            WM_NCACTIVATE => DefSubclassProc(h, msg, w, LPARAM(-1)),
            _ => DefSubclassProc(h, msg, w, l),
        }
    }
}

/// Turns one of our windows into an overlay. Cheap to call repeatedly.
pub fn make_overlay(title: &str) {
    let Some(hwnd) = own_window(title) else { return };
    unsafe {
        // A window property marks the windows already done; it disappears with the window.
        let mark = w!("PulsoOverlay");
        if !GetPropW(hwnd, mark).is_invalid() {
            return;
        }
        let _ = SetPropW(hwnd, mark, Some(HANDLE(std::ptr::dangling_mut())));
        let _ = SetWindowSubclass(hwnd, Some(overlay_proc), 1, 0);
        // Windows 11 outlines every window unless told otherwise.
        let none = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &none as *const _ as *const _, 4);
        // Writing the styles back sends them through the filter.
        for index in [GWL_STYLE, GWL_EXSTYLE] {
            SetWindowLongPtrW(hwnd, index, GetWindowLongPtrW(hwnd, index));
        }
        let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, flags);
    }
}

/// Moves an overlay with the pointer until the button is released.
pub fn drag_overlay(title: &str) {
    if let Some(h) = own_window(title) {
        unsafe {
            let _ = ReleaseCapture();
            let _ = PostMessageW(Some(h), WM_NCLBUTTONDOWN, WPARAM(HTCAPTION as usize), LPARAM(0));
        }
    }
}

/// The panel's maximize button in client pixels, and whether the pointer is on it.
static MAX_BUTTON: Mutex<[i32; 4]> = Mutex::new([0; 4]);
static MAX_HOVER: AtomicBool = AtomicBool::new(false);
/// The window that already has the app's own title bar.
static EMBEDDED: AtomicIsize = AtomicIsize::new(0);

pub fn set_maximize_button(r: eframe::egui::Rect) {
    *MAX_BUTTON.lock().unwrap() = [r.left(), r.top(), r.right(), r.bottom()].map(|v| v as i32);
}

pub fn maximize_hovered() -> bool {
    MAX_HOVER.load(Ordering::Relaxed)
}

/// Thickness of the resize border.
fn border(h: HWND) -> i32 {
    unsafe {
        let dpi = GetDpiForWindow(h);
        GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    }
}

/// Gives the native title bar's space to the app. The window keeps its native frame, so the
/// shadow, round corners, resizing, snapping and animations stay those of Windows.
unsafe extern "system" fn panel_proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
    let hover = |on: bool| {
        if MAX_HOVER.swap(on, Ordering::Relaxed) != on {
            unsafe {
                let _ = InvalidateRect(Some(h), None, false);
            }
        }
    };
    let on_max = w.0 as u32 == HTMAXBUTTON;
    unsafe {
        match msg {
            WM_NCCALCSIZE if w.0 != 0 => {
                // SAFETY: with wparam set, Windows passes a valid NCCALCSIZE_PARAMS.
                let params = l.0 as *mut NCCALCSIZE_PARAMS;
                let top = (*params).rgrc[0].top;
                let result = DefSubclassProc(h, msg, w, l);
                // A maximized window extends past the screen by its border.
                (*params).rgrc[0].top = top + if IsZoomed(h).as_bool() { border(h) } else { 0 };
                result
            }
            WM_NCDESTROY => {
                EMBEDDED.store(0, Ordering::Relaxed);
                DefSubclassProc(h, msg, w, l)
            }
            WM_NCHITTEST => {
                let result = DefSubclassProc(h, msg, w, l);
                if result.0 as u32 != HTCLIENT {
                    return result;
                }
                let mut p = POINT { x: l.0 as i16 as i32, y: (l.0 >> 16) as i16 as i32 };
                let _ = ScreenToClient(h, &mut p);
                let b = *MAX_BUTTON.lock().unwrap();
                if !IsZoomed(h).as_bool() && p.y < border(h) {
                    LRESULT(HTTOP as isize)
                } else if p.x >= b[0] && p.x < b[2] && p.y >= b[1] && p.y < b[3] {
                    LRESULT(HTMAXBUTTON as isize)
                } else {
                    result
                }
            }
            WM_NCMOUSEMOVE => {
                hover(on_max);
                if on_max {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE | TME_NONCLIENT,
                        hwndTrack: h,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut track);
                }
                DefSubclassProc(h, msg, w, l)
            }
            WM_NCMOUSELEAVE | WM_MOUSEMOVE => {
                hover(false);
                DefSubclassProc(h, msg, w, l)
            }
            // The default handler would draw an old-style button here.
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if on_max => LRESULT(0),
            WM_NCLBUTTONUP if on_max => {
                hover(false);
                let _ = ShowWindow(h, if IsZoomed(h).as_bool() { SW_RESTORE } else { SW_MAXIMIZE });
                LRESULT(0)
            }
            _ => DefSubclassProc(h, msg, w, l),
        }
    }
}

/// Brings back a window that is minimized; otherwise does nothing.
pub fn unminimize(title: &str) {
    if let Some(h) = own_window(title) {
        unsafe {
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
        }
    }
}

/// Replaces the native title bar of the panel with the app's own. Cheap to call repeatedly.
pub fn embed_title_bar(title: &str, _: f32) {
    if EMBEDDED.load(Ordering::Relaxed) != 0 {
        return;
    }
    let Some(hwnd) = own_window(title) else { return };
    EMBEDDED.store(hwnd.0 as isize, Ordering::Relaxed);
    unsafe {
        let _ = SetWindowSubclass(hwnd, Some(panel_proc), 2, 0);
        // COLORREF is 0x00BBGGRR; the same line colour used inside the app.
        let line: u32 = 0x003c302a;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &line as *const _ as *const _, 4);
        let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, flags);
    }
}

/// Opens the menu at the pointer, owned by the first of these windows that exists.
pub fn show_menu(menu: &Menu, titles: &[&str]) {
    if let Some(h) = titles.iter().find_map(|t| own_window(t)) {
        // SAFETY: the handle belongs to a live window of this thread.
        unsafe { menu.show_context_menu_for_hwnd(h.0 as isize, None) };
    }
}

/// A taskbar handle and the horizontal spans (pixels) its buttons take; None until first read.
type Taken = (isize, Vec<(i32, i32)>);
static TAKEN: Mutex<Option<Taken>> = Mutex::new(None);

/// Reads the buttons of the taskbar on `screen()` through UI Automation every few seconds.
/// `screen` returns None while the strip is off.
pub fn watch_taskbar(screen: impl Fn() -> Option<usize> + Send + 'static) {
    std::thread::spawn(move || {
        let automation: windows::core::Result<IUIAutomation> = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
        };
        let Ok(automation) = automation else { return };
        let mut next = Instant::now();
        let mut failed = false;
        loop {
            if let Some(bar) = screen().and_then(taskbar) {
                // A newly chosen taskbar is read at once; otherwise every 3 seconds.
                let known = TAKEN.lock().unwrap().as_ref().is_some_and(|t| t.0 == bar.0 as isize);
                let now = Instant::now();
                if now >= next || (!known && !failed) {
                    let spans = taskbar_buttons(&automation, bar).unwrap_or_default();
                    // Each read is work for Explorer too: ask less often if it is slow or has no answer.
                    failed = spans.is_empty();
                    let slow = now.elapsed() > Duration::from_millis(300);
                    next = Instant::now() + Duration::from_secs(if failed || slow { 30 } else { 3 });
                    if !failed {
                        *TAKEN.lock().unwrap() = Some((bar.0 as isize, spans));
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}

fn taskbar_buttons(a: &IUIAutomation, bar: HWND) -> windows::core::Result<Vec<(i32, i32)>> {
    unsafe {
        let button = a.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_ButtonControlTypeId.0))?;
        let cache = a.CreateCacheRequest()?;
        cache.AddProperty(UIA_BoundingRectanglePropertyId)?;
        let found = a.ElementFromHandle(bar)?.FindAllBuildCache(TreeScope_Descendants, &button, &cache)?;
        (0..found.Length()?)
            .map(|i| found.GetElement(i)?.CachedBoundingRectangle().map(|r| (r.left, r.right)))
            .collect()
    }
}

/// The free stretch of `start..end` where `width` fits, by side; None if nothing fits.
fn free_slot(start: i32, end: i32, taken: &[(i32, i32)], width: i32, side: StripSide) -> Option<i32> {
    let mut spans: Vec<_> = taken.iter().copied().filter(|s| s.1 > s.0 && s.1 > start && s.0 < end).collect();
    spans.push((end, end));
    spans.sort();
    let mut gaps = Vec::new();
    let mut at = start;
    for (l, r) in spans {
        if l - at >= width {
            gaps.push((at, l));
        }
        at = at.max(r);
    }
    match side {
        StripSide::Left => gaps.first().map(|g| g.0),
        StripSide::Right => gaps.last().map(|g| g.1 - width),
    }
}

/// Where the strip fits on the taskbar without covering any button (left, top, right, bottom).
pub fn strip_rect(width_points: f32, side: StripSide, screen: usize) -> Option<RECT> {
    let bar = taskbar(screen)?;
    let r = rect_of(bar)?;
    let scale = unsafe { GetDpiForWindow(bar) }.max(96) as f32 / 96.0;
    let margin = (6.0 * scale) as i32;
    let width = (width_points * scale) as i32;
    let tray = unsafe { FindWindowExW(Some(bar), None, w!("TrayNotifyWnd"), PCWSTR::null()) }.ok().and_then(rect_of);
    let end = tray.map_or(r.right, |t| t.left);
    let taken = TAKEN.lock().unwrap();
    let (_, spans) = taken.as_ref().filter(|t| t.0 == bar.0 as isize)?;
    let x = free_slot(r.left, end, spans, width + 2 * margin, side)? + margin;
    Some(RECT { left: x, top: r.top, right: x + width, bottom: r.bottom })
}

/// The strip's handle, for the foreground hook.
static STRIP: AtomicIsize = AtomicIsize::new(0);

/// Raises the strip as soon as another window is activated, which is when the taskbar may cover it.
/// Must be called on the thread that runs the message loop.
pub fn keep_strip_on_top() {
    unsafe extern "system" fn changed(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
        let strip = STRIP.load(Ordering::Relaxed);
        if strip != 0 {
            // A stale handle only makes this call fail.
            unsafe {
                let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
                let _ = SetWindowPos(HWND(strip as *mut _), Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
            }
        }
    }
    unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(changed),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
    }
}

/// Moves the strip into place and back on top whenever the taskbar covers it.
pub fn place_strip(hwnd: HWND, want: RECT, screen: usize) {
    STRIP.store(hwnd.0 as isize, Ordering::Relaxed);
    let covered = taskbar(screen).is_some_and(|bar| is_above(bar, hwnd));
    if covered || rect_of(hwnd) != Some(want) {
        let (w, h) = (want.right - want.left, want.bottom - want.top);
        unsafe {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), want.left, want.top, w, h, SWP_NOACTIVATE);
        }
    }
}

/// True if `a` is higher than `b` in the z-order.
fn is_above(a: HWND, b: HWND) -> bool {
    let mut h = b;
    // The z-order can change while walking it, so the walk is bounded.
    for _ in 0..500 {
        match unsafe { GetWindow(h, GW_HWNDPREV) } {
            Ok(prev) if prev == a => return true,
            Ok(prev) if !prev.is_invalid() => h = prev,
            _ => return false,
        }
    }
    false
}

/// The monitor covered by a full-screen foreground app (game, video), if any.
pub fn fullscreen_monitor() -> Option<isize> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return None;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        let mut buf = [0u16; 64];
        let n = GetClassNameW(fg, &mut buf) as usize;
        let class = String::from_utf16_lossy(&buf[..n]);
        // The desktop, Start, Search and Task View also span the monitor.
        let shell =
            ["Progman", "WorkerW", "Shell_TrayWnd", "Windows.UI.Core.CoreWindow", "XamlExplorerHostIslandWindow"];
        if pid == GetCurrentProcessId() || shell.contains(&class.as_str()) {
            return None;
        }
        // A maximized normal window covers the monitor when the taskbar auto-hides.
        if IsZoomed(fg).as_bool() && GetWindowLongPtrW(fg, GWL_STYLE) as u32 & WS_CAPTION.0 == WS_CAPTION.0 {
            return None;
        }
        let monitor = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let (r, m) = (rect_of(fg)?, info.rcMonitor);
        (r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom).then_some(monitor.0 as isize)
    }
}

pub fn monitor_at(x: i32, y: i32) -> Option<isize> {
    let m = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
    (!m.is_invalid()).then_some(m.0 as isize)
}

pub fn taskbar_monitor(screen: usize) -> Option<isize> {
    let m = unsafe { MonitorFromWindow(taskbar(screen)?, MONITOR_DEFAULTTONEAREST) };
    Some(m.0 as isize)
}

/// Primary work area in pixels (left, top, right, bottom) and its scale.
pub fn work_area() -> ([i32; 4], f32) {
    let mut r = RECT { left: 0, top: 0, right: 1280, bottom: 720 };
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut r as *mut _ as *mut _), Default::default());
        ([r.left, r.top, r.right, r.bottom], GetDpiForSystem().max(96) as f32 / 96.0)
    }
}

/// Whether the taskbar uses the light theme.
pub fn light_taskbar() -> bool {
    let (mut v, mut n) = (0u32, 4u32);
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut _ as *mut _),
            Some(&mut n),
        )
        .is_ok()
            && v == 1
    }
}

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

pub fn autostart() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, w!("Pulso"), RRF_RT_REG_SZ, None, None, None).is_ok() }
}

pub fn set_autostart(on: bool) -> bool {
    unsafe {
        if !on {
            return RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, w!("Pulso")).is_ok();
        }
        let Ok(exe) = std::env::current_exe() else { return false };
        let cmd: Vec<u16> = format!("\"{}\" --segundo-plano\0", exe.display()).encode_utf16().collect();
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            RUN,
            w!("Pulso"),
            REG_SZ.0,
            Some(cmd.as_ptr() as *const _),
            (cmd.len() * 2) as u32,
        )
        .is_ok()
    }
}

/// Ends every process in the list; returns how many could not be ended.
pub fn kill(pids: &[u32]) -> usize {
    pids.iter()
        .filter(|&&pid| unsafe {
            let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) else { return true };
            let failed = TerminateProcess(h, 1).is_err();
            let _ = CloseHandle(h);
            failed
        })
        .count()
}

/// Returns false when another copy is running, after asking it to show its panel.
/// Otherwise `on_open` runs each time a later copy is launched.
pub fn single_instance(on_open: impl Fn() + Send + 'static) -> bool {
    unsafe {
        let Ok(event) = CreateEventW(
            None,
            false,
            false,
            &HSTRING::from(if cfg!(feature = "prueba") { "Local\\PulsoPrueba" } else { "Local\\PulsoOpenPanel" }),
        ) else {
            return true;
        };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // Lets the running copy take the foreground on behalf of this one.
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = SetEvent(event);
            return false;
        }
        let raw = event.0 as isize;
        std::thread::spawn(move || {
            while WaitForSingleObject(HANDLE(raw as *mut _), INFINITE) == WAIT_OBJECT_0 {
                on_open();
            }
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slots_never_cover_buttons() {
        // The real layout this was designed on: widgets button, centred icons, then the tray.
        let taken = [(631, 1204), (6, 158)];
        assert_eq!(free_slot(0, 1262, &taken, 312, StripSide::Left), Some(158));
        assert_eq!(free_slot(0, 1262, &taken, 312, StripSide::Right), Some(319));
        assert_eq!(free_slot(0, 1262, &[(6, 158)], 312, StripSide::Right), Some(950));
        assert_eq!(free_slot(0, 1262, &[(200, 1100)], 312, StripSide::Left), None);
    }
}
