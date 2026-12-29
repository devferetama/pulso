//! Pulso: a PC monitor with a panel, a floating widget and a taskbar strip.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod charts;
mod guard;
mod icon;
#[cfg_attr(windows, path = "metrics/windows.rs")]
#[cfg_attr(target_os = "macos", path = "metrics/macos.rs")]
mod metrics;
mod model;
mod overlay;
mod panel;
#[cfg_attr(windows, path = "platform/windows.rs")]
#[cfg_attr(target_os = "macos", path = "platform/macos.rs")]
mod platform;
mod sampling;
mod theme;
#[cfg(windows)]
mod update;

use eframe::egui::{self, ViewportBuilder, ViewportCommand, ViewportId, WindowLevel};
use model::{Settings, Shared};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

/// Set by the overlays; the root shows the native menu.
pub static MENU_REQUEST: AtomicBool = AtomicBool::new(false);
static QUIT: AtomicBool = AtomicBool::new(false);

const WIDGET_TITLE: &str = "Pulso widget";
#[cfg(windows)]
const STRIP_TITLE: &str = "Pulso barra";

fn panel_id() -> ViewportId {
    ViewportId::from_hash_of("panel")
}
fn widget_id() -> ViewportId {
    ViewportId::from_hash_of("widget")
}
#[cfg(windows)]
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
    paces: [Arc<Mutex<guard::Pace>>; 3],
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

        #[cfg(windows)]
        {
            let s = shared.clone();
            platform::keep_strip_on_top();
            platform::watch_taskbar(move || {
                let s = s.settings.lock().unwrap();
                s.strip.then_some(s.strip_screen)
            });
        }

        #[cfg(target_os = "macos")]
        {
            let (s, c) = (shared.clone(), ctx.clone());
            platform::on_reopen(move || {
                s.open_panel();
                c.request_repaint_of(ViewportId::ROOT);
            });
        }

        // Reuse the saved place if that monitor still exists; otherwise the top right corner.
        let ([_, top, right, _], scale) = platform::work_area();
        let saved = shared.settings.lock().unwrap().widget_pos;
        let center = overlay::WIDGET_SIZE / 2.0;
        let on_screen = |p: &[f32; 2]| {
            platform::monitor_at(((p[0] + center.x) * scale) as i32, ((p[1] + center.y) * scale) as i32).is_some()
        };
        let corner = [right as f32 / scale - overlay::WIDGET_SIZE.x - 20.0, top as f32 / scale + 20.0];
        let widget_start = saved.filter(on_screen).unwrap_or(corner);

        Self {
            shared,
            panel: Default::default(),
            tray,
            menu,
            frames: 0,
            painted: 0,
            paces: Default::default(),
            widget_start,
        }
    }

    fn windows(&mut self, ctx: &egui::Context) {
        #[allow(unused_mut)]
        let mut settings = self.shared.settings.lock().unwrap().clone();
        #[cfg(feature = "prueba")]
        if testing("recrear") {
            (settings.widget, settings.strip) = (self.frames % 4 < 2, self.frames % 4 < 2);
        }
        let samples = self.shared.history.lock().unwrap().pushed;
        let fresh = samples != self.painted;
        self.painted = samples;
        let covered = if settings.hide_in_fullscreen { platform::fullscreen_monitor() } else { None };

        if self.shared.panel_open.load(Ordering::Relaxed) {
            // Centred in the space left by the taskbar, and never larger than it.
            let ([l, t, r, b], scale) = platform::work_area();
            let area = [l, t, r, b].map(|v| v as f32 / scale);
            let (room_x, room_y) = (area[2] - area[0], area[3] - area[1]);
            let (w, h) = (room_x.min(1240.0), (room_y - 16.0).min(800.0));
            let builder = ViewportBuilder::default()
                .with_title("Pulso")
                .with_position([area[0] + (room_x - w) / 2.0, area[1] + (room_y - h) / 2.0])
                .with_icon(egui::IconData { rgba: icon::rgba(64), width: 64, height: 64 })
                .with_inner_size([w, h])
                .with_min_inner_size([420.0, 420.0])
                // macOS keeps its three buttons, drawn over our own top bar.
                .with_fullsize_content_view(true)
                .with_titlebar_shown(false)
                .with_title_shown(false);
            let (shared, state, pace) = (self.shared.clone(), self.panel.clone(), self.paces[0].clone());
            ctx.show_viewport_deferred(panel_id(), builder, move |ui, _| {
                pace.lock().unwrap().wait();
                provoke(ui.ctx());
                panel::show(ui, &shared, &mut state.lock().unwrap());
            });
            let focus = self.shared.focus_panel.load(Ordering::Relaxed);
            if focus {
                // A minimized window is not painted, so it cannot restore itself.
                platform::unminimize("Pulso");
            }
            if fresh || focus {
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
        let ppp = platform::work_area().1;
        let widget_monitor = platform::monitor_at((pos[0] * ppp) as i32 + 40, (pos[1] * ppp) as i32 + 40);
        if settings.widget && (covered.is_none() || covered != widget_monitor) {
            let level = if settings.widget_on_top { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal };
            let builder = overlay(WIDGET_TITLE)
                .with_inner_size(overlay::WIDGET_SIZE)
                .with_position(self.widget_start)
                .with_window_level(level);
            let (shared, pace) = (self.shared.clone(), self.paces[1].clone());
            ctx.show_viewport_deferred(widget_id(), builder, move |ui, _| {
                pace.lock().unwrap().wait();
                provoke(ui.ctx());
                overlay::widget(ui, &shared);
            });
            if fresh {
                ctx.request_repaint_of(widget_id());
            }
            platform::make_overlay(WIDGET_TITLE);
        } else {
            // The next time it appears, it returns to where it was.
            self.widget_start = pos;
        }

        #[cfg(windows)]
        self.strip(ctx, &settings, covered, fresh, overlay(STRIP_TITLE));
    }

    /// The meters over the taskbar. On macOS they are text next to the menu bar icon.
    #[cfg(windows)]
    fn strip(
        &self,
        ctx: &egui::Context,
        settings: &Settings,
        covered: Option<isize>,
        fresh: bool,
        overlay: ViewportBuilder,
    ) {
        let ppp = platform::work_area().1;
        let place = |width| platform::strip_rect(width, settings.strip_side, settings.strip_screen);
        // Without room for the temperatures, the strip falls back to its short form.
        let wide = (settings.strip_temps && !overlay::strip_temps(&self.shared.snap.lock().unwrap()).is_empty())
            .then(|| place(overlay::STRIP_WIDTH_TEMPS))
            .flatten();
        let temps = wide.is_some();
        let width = if temps { overlay::STRIP_WIDTH_TEMPS } else { overlay::STRIP_WIDTH };
        let slot = wide.or_else(|| place(width));
        if let Some(slot) = slot
            && settings.strip
            && (covered.is_none() || covered != platform::taskbar_monitor(settings.strip_screen))
        {
            let builder = overlay
                .with_inner_size([width, (slot.bottom - slot.top) as f32 / ppp])
                .with_position([slot.left as f32 / ppp, slot.top as f32 / ppp])
                .with_window_level(WindowLevel::AlwaysOnTop);
            let (shared, pace, light) = (self.shared.clone(), self.paces[2].clone(), platform::light_taskbar());
            ctx.show_viewport_deferred(strip_id(), builder, move |ui, _| {
                pace.lock().unwrap().wait();
                overlay::strip(ui, &shared, light, temps);
            });
            if fresh {
                ctx.request_repaint_of(strip_id());
            }
            platform::make_overlay(STRIP_TITLE);
            if let Some(h) = platform::own_window(STRIP_TITLE) {
                platform::place_strip(h, slot, settings.strip_screen);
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
        #[cfg(target_os = "macos")]
        if let Some(tray) = &self.tray
            && self.frames % 4 == 0
        {
            let shown = self.shared.settings.lock().unwrap().strip.then(|| {
                let s = self.shared.snap.lock().unwrap();
                let gpu = s.gpu.as_ref().map(|g| format!("  GPU {}", theme::pct(g.load))).unwrap_or_default();
                format!("CPU {}{gpu}  RAM {}", theme::pct(s.cpu), theme::pct(overlay::mem_pct(&s)))
            });
            tray.set_title(Some(shown.unwrap_or_default()));
        }
        if MENU_REQUEST.swap(false, Ordering::Relaxed) {
            #[cfg(windows)]
            platform::show_menu(&self.menu, &[STRIP_TITLE, WIDGET_TITLE]);
            #[cfg(target_os = "macos")]
            platform::show_menu(&self.menu, &[WIDGET_TITLE]);
        }
        ctx.request_repaint_after(Duration::from_millis(250));
    }

    fn ui(&mut self, _: &mut egui::Ui, _: &mut eframe::Frame) {}

    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }
}

#[cfg(feature = "prueba")]
fn testing(what: &str) -> bool {
    std::env::var("PULSO_PRUEBA").is_ok_and(|v| v == what)
}

/// Test builds only: asks for a new frame at once, as a mouse that never stops would.
fn provoke(_ctx: &egui::Context) {
    #[cfg(feature = "prueba")]
    if testing("repintar") {
        _ctx.request_repaint();
    }
}

/// Test builds only: failures the guard has to stop.
#[cfg(feature = "prueba")]
fn misbehave() {
    if testing("cpu") {
        for _ in 0..4 {
            std::thread::spawn(|| {
                loop {
                    std::hint::spin_loop();
                }
            });
        }
    }
    if testing("panico") {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(6));
            panic!("falla de prueba");
        });
    }
    if testing("memoria") {
        std::thread::spawn(|| {
            loop {
                std::mem::forget(vec![1u8; 20 << 20]);
                std::thread::sleep(Duration::from_millis(500));
            }
        });
    }
}

fn main() -> eframe::Result {
    if std::env::args().any(|a| a == guard::NOTICE_ARG) {
        guard::show_notice();
        return Ok(());
    }
    #[cfg(windows)]
    if let Some(code) = update::handle_args() {
        std::process::exit(code);
    }
    let shared = Arc::new(Shared::new(Settings::load()));
    let s = shared.clone();
    if !platform::single_instance(move || s.open_panel()) {
        return Ok(());
    }
    guard::start(shared.clone(), || QUIT.store(true, Ordering::Relaxed));
    #[cfg(windows)]
    update::start(shared.clone(), || QUIT.store(true, Ordering::Relaxed));
    #[cfg(feature = "prueba")]
    misbehave();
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
        // Lives in the menu bar: no Dock icon.
        #[cfg(target_os = "macos")]
        event_loop_builder: Some(Box::new(|b| {
            use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
            b.with_activation_policy(ActivationPolicy::Accessory);
        })),
        ..Default::default()
    };
    let result = eframe::run_native("Pulso", options, Box::new(|cc| Ok(Box::new(App::new(cc, shared)))));
    if let Err(e) = &result {
        guard::report(&format!("no pudo dibujar su ventana: {e}"));
    }
    result
}
