//! Windows: the process that is always running. It collects the data and shows the tray icon, the
//! taskbar strip and the widget without loading the graphics driver. The panel is another process.
use crate::link::{Event, FromPanel, Link, ToPanel};
use crate::model::{Settings, Shared, Show};
use crate::raster::Raster;
use crate::{MENU_REQUEST, QUIT, STRIP_TITLE, WIDGET_TITLE, guard, icon, metrics, overlay, platform, theme, update};
use eframe::egui::{self, CursorIcon, Modifiers, PointerButton, Pos2, Rect, pos2, vec2};
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

/// Something may have changed outside this thread; look at once.
const WM_WAKE: u32 = WM_APP + 1;
/// Follows the taskbar and full-screen apps.
const TICK: usize = 1;
/// One shot: paints what the frame cap left for later.
const LATE: usize = 2;

/// The hidden window that receives the timers and `WM_WAKE`.
static CONTROL: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    static STATE: RefCell<Option<Background>> = const { RefCell::new(None) };
}

fn control() -> HWND {
    HWND(CONTROL.load(Ordering::Relaxed) as *mut _)
}

fn wake() {
    let _ = unsafe { PostMessageW(Some(control()), WM_WAKE, WPARAM(0), LPARAM(0)) };
}

fn rect_of(h: HWND) -> RECT {
    let mut r = RECT::default();
    let _ = unsafe { GetWindowRect(h, &mut r) };
    r
}

/// A bitmap in memory that the system can compose with transparency.
struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    pixels: *mut u32,
    size: SIZE,
}

impl Canvas {
    fn new(size: SIZE) -> Option<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size.cx,
                biHeight: -size.cy, // top row first
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        unsafe {
            let dc = CreateCompatibleDC(None);
            match CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bitmap) if !bits.is_null() => {
                    let old = SelectObject(dc, bitmap.into());
                    Some(Self { dc, bitmap, old, pixels: bits.cast(), size })
                }
                _ => {
                    let _ = DeleteDC(dc);
                    None
                }
            }
        }
    }

    fn pixels(&mut self) -> &mut [u32] {
        // SAFETY: the bitmap has exactly this many 32-bit pixels and lives as long as `self`.
        unsafe { std::slice::from_raw_parts_mut(self.pixels, (self.size.cx * self.size.cy) as usize) }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// The strip or the widget: a borderless window that never takes the focus.
struct Overlay {
    hwnd: HWND,
    ctx: egui::Context,
    raster: Raster,
    canvas: Option<Canvas>,
    events: Vec<egui::Event>,
    /// Pixels per point.
    scale: f32,
    painted: Option<Instant>,
    tracking: bool,
    cursor: CursorIcon,
    on_top: Option<bool>,
}

impl Overlay {
    fn new(title: &str, at: RECT, scale: f32) -> Option<Self> {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("PulsoMedidor"),
                &HSTRING::from(title),
                WS_POPUP,
                at.left,
                at.top,
                at.right - at.left,
                at.bottom - at.top,
                None,
                None,
                None,
                None,
            )
        }
        .ok()?;
        let ctx = egui::Context::default();
        theme::install(&ctx);
        Some(Self {
            hwnd,
            ctx,
            raster: Raster::default(),
            canvas: None,
            events: Vec::new(),
            scale,
            painted: None,
            tracking: false,
            cursor: CursorIcon::Default,
            on_top: None,
        })
    }

    /// Paints now, or returns how long to wait to respect the frame cap.
    fn paint(&mut self, start: Instant, add: impl FnMut(&mut egui::Ui)) -> Option<Duration> {
        if let Some(rest) = self.painted.and_then(|t| guard::frame_time().checked_sub(t.elapsed()))
            && !rest.is_zero()
        {
            return Some(rest);
        }
        self.painted = Some(Instant::now());
        guard::count_frame();

        let r = rect_of(self.hwnd);
        let size = SIZE { cx: r.right - r.left, cy: r.bottom - r.top };
        if size.cx <= 0 || size.cy <= 0 || size.cx > 4096 || size.cy > 4096 {
            return None;
        }
        // Positions are saved in points of the main scale, whatever the screen of the window.
        let main = platform::work_area().1;
        let corner = pos2(r.left as f32, r.top as f32) / main;
        let viewport = egui::ViewportInfo {
            native_pixels_per_point: Some(self.scale),
            outer_rect: Some(Rect::from_min_size(corner, vec2(size.cx as f32, size.cy as f32) / main)),
            ..Default::default()
        };
        let input = egui::RawInput {
            viewports: std::iter::once((egui::ViewportId::ROOT, viewport)).collect(),
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(size.cx as f32, size.cy as f32) / self.scale)),
            max_texture_side: Some(1024),
            time: Some(start.elapsed().as_secs_f64()),
            events: std::mem::take(&mut self.events),
            ..Default::default()
        };
        let out = self.ctx.run_ui(input, add);
        self.cursor = out.platform_output.cursor_icon;
        let meshes = self.ctx.tessellate(out.shapes, out.pixels_per_point);
        if self.canvas.as_ref().is_none_or(|c| c.size != size) {
            self.canvas = Canvas::new(size);
        }
        let canvas = self.canvas.as_mut()?;
        let (w, h) = (size.cx as usize, size.cy as usize);
        self.raster.paint(out.textures_delta, &meshes, out.pixels_per_point, w, h, canvas.pixels());
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
            ..Default::default()
        };
        let (dc, from) = (Some(canvas.dc), POINT::default());
        unsafe {
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                None,
                Some(&size),
                dc,
                Some(&from),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            if !IsWindowVisible(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
        }
        // egui asks for a second frame after some events, such as the pointer entering.
        let again = out.viewport_output.get(&egui::ViewportId::ROOT)?.repaint_delay;
        (again < Duration::from_millis(100)).then(|| again.max(guard::frame_time()))
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

struct Background {
    shared: Arc<Shared>,
    start: Instant,
    tray: Option<TrayIcon>,
    menu: Menu,
    strip: Option<Overlay>,
    /// The form of the strip that fits.
    strip_show: Show,
    widget: Option<Overlay>,
    /// Where the widget appears, in points of the main scale.
    widget_at: [f32; 2],
    /// Samples already shown.
    seen: usize,
    ticks: u32,
    link: Option<Link>,
    /// The panel said it is closing; a request to open it now needs a new one.
    closing: bool,
    /// The settings the panel has.
    known: Settings,
    from_panel: (Sender<Event>, Receiver<Event>),
}

impl Background {
    fn new(shared: Arc<Shared>) -> Self {
        let menu = Menu::new();
        let _ = menu.append_items(&[
            &MenuItem::with_id("panel", "Abrir panel", true, None),
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id("widget", "Mostrar u ocultar widget", true, None),
            &MenuItem::with_id("strip", "Mostrar u ocultar medidores en la barra", true, None),
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id("quit", "Salir de Pulso", true, None),
        ]);
        let s = shared.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
            match e.id.0.as_str() {
                "panel" => s.open_panel(),
                "widget" => s.edit(|s| s.widget = !s.widget),
                "strip" => s.edit(|s| s.strip = !s.strip),
                "quit" => QUIT.store(true, Ordering::Relaxed),
                _ => {}
            }
            wake();
        })));
        let s = shared.clone();
        TrayIconEvent::set_event_handler(Some(move |e| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                s.open_panel();
                wake();
            }
        }));
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu.clone()))
            .with_menu_on_left_click(false)
            .with_tooltip("Pulso")
            .with_icon(Icon::from_rgba(icon::rgba(32), 32, 32).expect("valid icon"))
            .build()
            .ok();

        // Reuse the saved place if that monitor still exists; otherwise the top right corner.
        let ([_, top, right, _], scale) = platform::work_area();
        let saved = shared.settings.lock().unwrap().widget_pos;
        let center = overlay::WIDGET_SIZE / 2.0;
        let on_screen = |p: &[f32; 2]| {
            platform::monitor_at(((p[0] + center.x) * scale) as i32, ((p[1] + center.y) * scale) as i32).is_some()
        };
        let corner = [right as f32 / scale - overlay::WIDGET_SIZE.x - 20.0, top as f32 / scale + 20.0];
        Self {
            start: Instant::now(),
            tray,
            menu,
            strip: None,
            strip_show: Show::default(),
            widget: None,
            widget_at: saved.filter(on_screen).unwrap_or(corner),
            seen: 0,
            ticks: 0,
            link: None,
            closing: false,
            known: Settings::default(),
            from_panel: channel(),
            shared,
        }
    }

    fn tick(&mut self) {
        if QUIT.load(Ordering::Relaxed) {
            self.tray.take(); // removes the icon from the tray
            std::process::exit(0); // the panel ends when its input does
        }
        let pushed = self.shared.history.lock().unwrap().pushed;
        let fresh = pushed != self.seen;
        self.seen = pushed;
        self.panel(fresh);
        self.place();
        if fresh {
            self.paint();
            self.ticks += 1;
            if self.ticks % 2 == 0
                && let Some(tray) = &self.tray
            {
                let s = self.shared.snap.lock().unwrap();
                let gpu = s.gpu.as_ref().map(|g| format!("\nGPU {}", theme::pct(g.load))).unwrap_or_default();
                let text = format!("Pulso\nCPU {}{gpu}\nRAM {}", theme::pct(s.cpu), theme::pct(overlay::mem_pct(&s)));
                drop(s);
                let _ = tray.set_tooltip(Some(text));
            }
        }
    }

    /// Opens the panel, feeds it and applies what it says.
    fn panel(&mut self, fresh: bool) {
        while let Ok(event) = self.from_panel.1.try_recv() {
            match event {
                Event::Said(FromPanel::Settings(mut s)) => {
                    self.shared.edit(|current| {
                        // The widget may have moved meanwhile; keep its live position.
                        s.widget_pos = current.widget_pos;
                        *current = s.clone();
                    });
                    self.known = s;
                }
                Event::Said(FromPanel::Closing) => self.closing = true,
                Event::Ended => {
                    self.link = None;
                    metrics::PANEL_PID.store(0, Ordering::Relaxed);
                    let again = self.closing && self.shared.focus_panel.load(Ordering::Relaxed);
                    self.closing = false;
                    self.shared.panel_open.store(again, Ordering::Relaxed);
                }
            }
        }
        let shared = &self.shared;
        if self.closing || !shared.panel_open.load(Ordering::Relaxed) {
            return;
        }
        let focus = shared.focus_panel.swap(false, Ordering::Relaxed);
        let mut message = ToPanel {
            focus,
            light: guard::light(),
            last_closed: guard::last_closed(),
            update: update::ready(),
            gpu: f32::from_bits(metrics::PANEL_GPU.load(Ordering::Relaxed)),
            ..Default::default()
        };
        let settings = shared.settings.lock().unwrap().clone();
        if let Some(link) = &self.link {
            if focus {
                let _ = unsafe { AllowSetForegroundWindow(link.pid) };
            }
            let changed = settings != self.known;
            if fresh || focus || changed {
                message.snap = fresh.then(|| shared.snap.lock().unwrap().clone());
                message.settings = changed.then(|| settings.clone());
                if link.send(message) {
                    self.known = settings;
                } else if focus {
                    shared.focus_panel.store(true, Ordering::Relaxed);
                }
            }
            return;
        }
        // If the last panel failed, its report is there: this one starts light and says so.
        guard::recover();
        message.light = guard::light();
        message.last_closed = guard::last_closed();
        message.history = Some(shared.history.lock().unwrap().export());
        message.snap = Some(shared.snap.lock().unwrap().clone());
        message.settings = Some(settings.clone());
        let tx = self.from_panel.0.clone();
        let opened = Link::open(message, move |e| {
            let _ = tx.send(e);
            wake();
        });
        match opened {
            Ok(link) => {
                let _ = unsafe { AllowSetForegroundWindow(link.pid) };
                metrics::PANEL_PID.store(link.pid, Ordering::Relaxed);
                self.known = settings;
                self.link = Some(link);
            }
            Err(_) => shared.panel_open.store(false, Ordering::Relaxed),
        }
    }

    /// Creates, moves or removes the strip and the widget.
    fn place(&mut self) {
        #[allow(unused_mut)]
        let mut settings = self.shared.settings.lock().unwrap().clone();
        #[cfg(feature = "prueba")]
        if crate::testing("recrear") {
            let on = self.start.elapsed().as_millis() / 250 % 4 < 2;
            (settings.widget, settings.strip) = (on, on);
        }
        // Windows are dropped, not hidden, under full-screen apps: nothing is drawn during a game.
        let covered = if settings.hide_in_fullscreen { platform::fullscreen_monitors() } else { Vec::new() };
        let free = |monitor: Option<isize>| !monitor.is_some_and(|m| covered.contains(&m));

        let place = |width| platform::strip_rect(width, settings.strip_side, settings.strip_screen);
        let snap = self.shared.snap.lock().unwrap().clone();
        let fits = overlay::strip_forms(&settings.strip_show).into_iter().find_map(|show| {
            let width = overlay::strip_width(&snap, &show);
            (width > 0.0).then(|| place(width)).flatten().map(|slot| (slot, width, show))
        });
        let slot = fits.filter(|_| settings.strip && free(platform::taskbar_monitor(settings.strip_screen)));
        let mut repaint = false;
        if let Some((slot, width, show)) = slot {
            let scale = (slot.right - slot.left) as f32 / width;
            if self.strip.is_none() {
                self.strip = Overlay::new(STRIP_TITLE, slot, scale);
                repaint = true;
            }
            if let Some(strip) = &mut self.strip {
                repaint |= rect_of(strip.hwnd) != slot || self.strip_show != show;
                strip.scale = scale;
                platform::place_strip(strip.hwnd, slot, settings.strip_screen);
            }
            self.strip_show = show;
        } else {
            self.strip = None;
        }

        let main = platform::work_area().1;
        let pos = settings.widget_pos.unwrap_or(self.widget_at);
        let monitor = platform::monitor_at((pos[0] * main) as i32 + 40, (pos[1] * main) as i32 + 40);
        let wanted = overlay::widget_size(&settings.widget_show);
        if settings.widget && wanted.x > 0.0 && free(monitor) {
            if self.widget.is_none() {
                let (left, top) = ((self.widget_at[0] * main) as i32, (self.widget_at[1] * main) as i32);
                self.widget = Overlay::new(WIDGET_TITLE, RECT { left, top, right: left + 1, bottom: top + 1 }, main);
                repaint = true;
            }
            if let Some(widget) = &mut self.widget {
                // It can be dragged to a screen with another scale.
                let scale = unsafe { GetDpiForWindow(widget.hwnd) }.max(96) as f32 / 96.0;
                let size = wanted * scale;
                let (w, h) = (size.x.round() as i32, size.y.round() as i32);
                let r = rect_of(widget.hwnd);
                let resized = (r.right - r.left, r.bottom - r.top) != (w, h);
                if resized || widget.on_top != Some(settings.widget_on_top) {
                    let level = if settings.widget_on_top { HWND_TOPMOST } else { HWND_NOTOPMOST };
                    let _ = unsafe { SetWindowPos(widget.hwnd, Some(level), 0, 0, w, h, SWP_NOMOVE | SWP_NOACTIVATE) };
                    widget.on_top = Some(settings.widget_on_top);
                    widget.scale = scale;
                    repaint = true;
                }
            }
        } else {
            self.widget = None;
            // The next time it appears, it returns to where it was.
            self.widget_at = pos;
        }
        if repaint {
            self.paint();
        }
    }

    fn paint(&mut self) {
        let mut late: Option<Duration> = None;
        let mut wait = |d: Option<Duration>| late = late.into_iter().chain(d).min();
        if let Some(strip) = &mut self.strip {
            let (light, show) = (platform::light_taskbar(), self.strip_show);
            wait(strip.paint(self.start, |ui| overlay::strip(ui, &self.shared, light, &show)));
        }
        if let Some(widget) = &mut self.widget {
            wait(widget.paint(self.start, |ui| overlay::widget(ui, &self.shared)));
        }
        if let Some(late) = late {
            unsafe { SetTimer(Some(control()), LATE, late.as_millis() as u32 + 1, None) };
        }
    }

    fn overlay(&mut self, h: HWND) -> Option<&mut Overlay> {
        [&mut self.strip, &mut self.widget].into_iter().flatten().find(|o| o.hwnd == h)
    }

    fn mouse(&mut self, h: HWND, msg: u32, l: LPARAM) {
        let Some(o) = self.overlay(h) else { return };
        let at = pos2(l.0 as i16 as f32, (l.0 >> 16) as i16 as f32) / o.scale;
        let mut button = |button, pressed| {
            o.events.push(egui::Event::PointerMoved(at));
            o.events.push(egui::Event::PointerButton { pos: at, button, pressed, modifiers: Modifiers::NONE });
            unsafe {
                if pressed {
                    SetCapture(h);
                } else {
                    let _ = ReleaseCapture();
                }
            }
        };
        match msg {
            WM_MOUSELEAVE => {
                o.tracking = false;
                o.events.push(egui::Event::PointerGone);
            }
            // A double click arrives as this second press: egui counts them by itself.
            WM_LBUTTONDOWN => button(PointerButton::Primary, true),
            WM_LBUTTONUP => button(PointerButton::Primary, false),
            WM_RBUTTONDOWN => button(PointerButton::Secondary, true),
            WM_RBUTTONUP => button(PointerButton::Secondary, false),
            _ => {
                // Only the last position matters, however fast the mouse reports.
                if matches!(o.events.last(), Some(egui::Event::PointerMoved(_))) {
                    o.events.pop();
                }
                o.events.push(egui::Event::PointerMoved(at));
                if !o.tracking {
                    o.tracking = true;
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: h,
                        dwHoverTime: 0,
                    };
                    let _ = unsafe { TrackMouseEvent(&mut track) };
                }
            }
        }
        self.paint();
    }
}

/// Runs `f` unless this thread is already inside the state (a message sent by our own calls).
/// The menu is shown afterwards, since it runs its own message loop.
fn with(f: impl FnOnce(&mut Background)) {
    let menu = STATE.with(|s| {
        let mut state = s.try_borrow_mut().ok()?;
        let b = state.as_mut()?;
        f(b);
        if b.shared.focus_panel.load(Ordering::Relaxed) {
            wake();
        }
        MENU_REQUEST.swap(false, Ordering::Relaxed).then(|| b.menu.clone())
    });
    if let Some(menu) = menu {
        platform::show_menu(&menu, &[STRIP_TITLE, WIDGET_TITLE]);
    }
}

unsafe extern "system" fn control_proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if w.0 == LATE => {
            let _ = unsafe { KillTimer(Some(h), LATE) };
            with(Background::paint);
        }
        WM_TIMER | WM_WAKE => with(Background::tick),
        _ => return unsafe { DefWindowProcW(h, msg, w, l) },
    }
    LRESULT(0)
}

unsafe extern "system" fn overlay_proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEMOVE | WM_MOUSELEAVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP => {
                with(|b| b.mouse(h, msg, l));
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            // The move loop swallows the release; without it the button would seem held forever.
            WM_EXITSIZEMOVE => {
                let _ = PostMessageW(Some(h), WM_LBUTTONUP, WPARAM(0), LPARAM(0));
                LRESULT(0)
            }
            WM_SETCURSOR if l.0 as u16 as u32 == HTCLIENT => {
                let mut grab = false;
                STATE.with(|s| {
                    if let Ok(mut s) = s.try_borrow_mut() {
                        let o = s.as_mut().and_then(|b| b.overlay(h));
                        grab = o.is_some_and(|o| o.cursor == CursorIcon::Grab);
                    }
                });
                if let Ok(cursor) = LoadCursorW(None, if grab { IDC_SIZEALL } else { IDC_ARROW }) {
                    SetCursor(Some(cursor));
                }
                LRESULT(1)
            }
            _ => DefWindowProcW(h, msg, w, l),
        }
    }
}

type Proc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

fn register(name: PCWSTR, proc: Proc) {
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: GetModuleHandleW(None).map(Into::into).unwrap_or_default(),
            lpszClassName: name,
            ..Default::default()
        };
        RegisterClassW(&class);
    }
}

pub fn run(shared: Arc<Shared>) {
    guard::keep_responsive();
    register(w!("PulsoControl"), control_proc);
    register(w!("PulsoMedidor"), overlay_proc);
    let window = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("PulsoControl"),
            PCWSTR::null(),
            Default::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
    };
    let Ok(window) = window else { return guard::report("no pudo crear su ventana de control") };
    CONTROL.store(window.0 as isize, Ordering::Relaxed);

    let background = Background::new(shared.clone());
    STATE.with(|s| *s.borrow_mut() = Some(background));
    platform::keep_strip_on_top();
    let s = shared.clone();
    platform::watch_taskbar(move || {
        let s = s.settings.lock().unwrap();
        s.strip.then_some(s.strip_screen)
    });
    metrics::spawn(shared, wake);
    wake();
    unsafe {
        SetTimer(Some(window), TICK, 250, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
