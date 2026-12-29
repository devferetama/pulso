//! Pulso: a PC monitor with a panel, a floating widget and a taskbar strip.
#![windows_subsystem = "windows"]

mod charts;
mod icon;
mod metrics;
mod model;
mod overlay;
mod panel;
mod theme;
mod win;

use eframe::egui::{self, ViewportBuilder, ViewportCommand, ViewportId, WindowLevel};
use model::{Settings, Shared};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tray_icon::menu::{ContextMenu, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

/// Set by the overlays; the root shows the native menu.
pub static MENU_REQUEST: AtomicBool = AtomicBool::new(false);
static QUIT: AtomicBool = AtomicBool::new(false);

const WIDGET_TITLE: &str = "Pulso widget";
const STRIP_TITLE: &str = "Pulso barra";

fn panel_id() -> ViewportId {
    ViewportId::from_hash_of("panel")
}
fn widget_id() -> ViewportId {
    ViewportId::from_hash_of("widget")
}
fn strip_id() -> ViewportId {
    ViewportId::from_hash_of("strip")
}

/// The root window stays hidden: it only owns the other windows and the tray icon.
struct App {
    shared: Arc<Shared>,
    panel: Arc<Mutex<panel::PanelState>>,
    tray: Option<TrayIcon>,
    menu: Menu,
    frames: u32,
    /// Samples already painted.
    painted: usize,
    widget_start: [f32; 2],
}

impl App {
    fn new(cc: &eframe::CreationContext, shared: Arc<Shared>) -> Self {
        let ctx = cc.egui_ctx.clone();
        theme::install(&ctx);

        let menu = Menu::new();
        let _ = menu.append_items(&[
            &MenuItem::with_id("panel", "Abrir panel", true, None),
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id("widget", "Mostrar u ocultar widget", true, None),
            &MenuItem::with_id("strip", "Mostrar u ocultar medidores en la barra", true, None),
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id("quit", "Salir de Pulso", true, None),
        ]);
        let (s, c) = (shared.clone(), ctx.clone());
        MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
            match e.id.0.as_str() {
                "panel" => s.open_panel(),
                "widget" => s.edit(|s| s.widget = !s.widget),
                "strip" => s.edit(|s| s.strip = !s.strip),
                "quit" => QUIT.store(true, Ordering::Relaxed),
                _ => {}
            }
            c.request_repaint_of(ViewportId::ROOT);
        })));
        let (s, c) = (shared.clone(), ctx.clone());
        TrayIconEvent::set_event_handler(Some(move |e| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                s.open_panel();
                c.request_repaint_of(ViewportId::ROOT);
            }
        }));
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu.clone()))
            .with_menu_on_left_click(false)
            .with_tooltip("Pulso")
            .with_icon(Icon::from_rgba(icon::rgba(32), 32, 32).expect("valid icon"))
            .build()
            .ok();

        let c = ctx.clone();
        // Only the root: asking for a window that is closed would make eframe open an empty one.
        metrics::spawn(shared.clone(), move || c.request_repaint_of(ViewportId::ROOT));

        let s = shared.clone();
        win::keep_strip_on_top();
        win::watch_taskbar(move || {
            let s = s.settings.lock().unwrap();
            s.strip.then_some(s.strip_screen)
        });

        // Reuse the saved place if that monitor still exists; otherwise the top right corner.
        let ([_, top, right, _], scale) = win::work_area();
        let saved = shared.settings.lock().unwrap().widget_pos;
        let center = overlay::WIDGET_SIZE / 2.0;
        let on_screen = |p: &[f32; 2]| {
            win::monitor_at(((p[0] + center.x) * scale) as i32, ((p[1] + center.y) * scale) as i32).is_some()
        };
        let corner = [right as f32 / scale - overlay::WIDGET_SIZE.x - 20.0, top as f32 / scale + 20.0];
        let widget_start = saved.filter(on_screen).unwrap_or(corner);

        Self { shared, panel: Default::default(), tray, menu, frames: 0, painted: 0, widget_start }
    }

    fn windows(&mut self, ctx: &egui::Context) {
        let settings = self.shared.settings.lock().unwrap().clone();
        let samples = self.shared.history.lock().unwrap().pushed;
        let fresh = samples != self.painted;
        self.painted = samples;
        let covered = if settings.hide_in_fullscreen { win::fullscreen_monitor() } else { None };

        if self.shared.panel_open.load(Ordering::Relaxed) {
            let builder = ViewportBuilder::default()
                .with_title("Pulso")
                .with_icon(egui::IconData { rgba: icon::rgba(64), width: 64, height: 64 })
                .with_inner_size([1240.0, 800.0])
                .with_min_inner_size([420.0, 420.0]);
            let (shared, state) = (self.shared.clone(), self.panel.clone());
            ctx.show_viewport_deferred(panel_id(), builder, move |ui, _| {
                panel::show(ui, &shared, &mut state.lock().unwrap());
            });
            if fresh || self.shared.focus_panel.load(Ordering::Relaxed) {
                ctx.request_repaint_of(panel_id());
            }
        }

        let overlay = |title: &str| {
            ViewportBuilder::default()
                .with_title(title)
                .with_decorations(false)
                .with_transparent(true)
                .with_resizable(false)
                .with_taskbar(false)
                .with_active(false)
                .with_has_shadow(false)
        };

        // Windows are dropped, not hidden, under full-screen apps: nothing is drawn during a game.
        let pos = settings.widget_pos.unwrap_or(self.widget_start);
        let ppp = win::work_area().1;
        let widget_monitor = win::monitor_at((pos[0] * ppp) as i32 + 40, (pos[1] * ppp) as i32 + 40);
        if settings.widget && (covered.is_none() || covered != widget_monitor) {
            let level = if settings.widget_on_top { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal };
            let builder = overlay(WIDGET_TITLE)
                .with_inner_size(overlay::WIDGET_SIZE)
                .with_position(self.widget_start)
                .with_window_level(level);
            let shared = self.shared.clone();
            ctx.show_viewport_deferred(widget_id(), builder, move |ui, _| overlay::widget(ui, &shared));
            if fresh {
                ctx.request_repaint_of(widget_id());
            }
            if let Some(h) = win::own_window(WIDGET_TITLE) {
                win::make_overlay(h);
            }
        } else {
            // The next time it appears, it returns to where it was.
            self.widget_start = pos;
        }

        let slot = win::strip_rect(overlay::STRIP_WIDTH, settings.strip_side, settings.strip_screen);
        if let Some(slot) = slot
            && settings.strip
            && (covered.is_none() || covered != win::taskbar_monitor(settings.strip_screen))
        {
            let builder = overlay(STRIP_TITLE)
                .with_inner_size([overlay::STRIP_WIDTH, (slot.bottom - slot.top) as f32 / ppp])
                .with_position([slot.left as f32 / ppp, slot.top as f32 / ppp])
                .with_window_level(WindowLevel::AlwaysOnTop);
            let (shared, light) = (self.shared.clone(), win::light_taskbar());
            ctx.show_viewport_deferred(strip_id(), builder, move |ui, _| overlay::strip(ui, &shared, light));
            if fresh {
                ctx.request_repaint_of(strip_id());
            }
            if let Some(h) = win::own_window(STRIP_TITLE) {
                win::make_overlay(h);
                win::place_strip(h, slot, settings.strip_screen);
            }
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if QUIT.load(Ordering::Relaxed) {
            self.tray.take(); // removes the icon from the tray
            std::process::exit(0);
        }
        // eframe shows the root after its first frame, so it is hidden right after that.
        self.frames = self.frames.saturating_add(1);
        if (2..5).contains(&self.frames) {
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }
        self.windows(ctx);
        if let Some(tray) = &self.tray
            && self.frames % 8 == 0
        {
            let s = self.shared.snap.lock().unwrap();
            let gpu = s.gpu.as_ref().map(|g| format!("\nGPU {}", theme::pct(g.load))).unwrap_or_default();
            let text = format!("Pulso\nCPU {}{gpu}\nRAM {}", theme::pct(s.cpu), theme::pct(overlay::mem_pct(&s)));
            drop(s);
            let _ = tray.set_tooltip(Some(text));
        }
        if MENU_REQUEST.swap(false, Ordering::Relaxed)
            && let Some(h) = win::own_window(STRIP_TITLE).or_else(|| win::own_window(WIDGET_TITLE))
        {
            // SAFETY: the handle belongs to a live window of this thread.
            unsafe { self.menu.show_context_menu_for_hwnd(h.0 as isize, None) };
        }
        ctx.request_repaint_after(Duration::from_millis(250));
    }

    fn ui(&mut self, _: &mut egui::Ui, _: &mut eframe::Frame) {}

    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }
}

fn main() -> eframe::Result {
    let shared = Arc::new(Shared::new(Settings::load()));
    let s = shared.clone();
    if !win::single_instance(move || s.open_panel()) {
        return Ok(());
    }
    if !std::env::args().any(|a| a == "--segundo-plano") {
        shared.open_panel();
    }
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("Pulso (base)")
            .with_inner_size([1.0, 1.0])
            .with_position([-32000.0, -32000.0])
            .with_decorations(false)
            .with_transparent(true)
            .with_taskbar(false)
            .with_active(false),
        persist_window: false,
        ..Default::default()
    };
    eframe::run_native("Pulso", options, Box::new(|cc| Ok(Box::new(App::new(cc, shared)))))
}
