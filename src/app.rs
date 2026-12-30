//! macOS: one process with a hidden root window, the menu bar icon, the panel and the widget.
use crate::model::Shared;
use crate::{MENU_REQUEST, QUIT, WIDGET_TITLE, guard, icon, metrics, overlay, panel, platform, provoke, theme};
use eframe::egui::{self, ViewportBuilder, ViewportCommand, ViewportId, WindowLevel};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

fn panel_id() -> ViewportId {
    ViewportId::from_hash_of("panel")
}
fn widget_id() -> ViewportId {
    ViewportId::from_hash_of("widget")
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
    paces: [Arc<Mutex<guard::Pace>>; 2],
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
        if crate::testing("recrear") {
            (settings.widget, settings.strip) = (self.frames % 4 < 2, self.frames % 4 < 2);
        }
        let samples = self.shared.history.lock().unwrap().pushed;
        let fresh = samples != self.painted;
        self.painted = samples;
        let covered = if settings.hide_in_fullscreen { platform::fullscreen_monitor() } else { None };

        if self.shared.panel_open.load(Ordering::Relaxed) {
            let (shared, state, pace) = (self.shared.clone(), self.panel.clone(), self.paces[0].clone());
            ctx.show_viewport_deferred(panel_id(), panel::window(), move |ui, _| {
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
        let size = overlay::widget_size(&settings.widget_show);
        if settings.widget && size.x > 0.0 && (covered.is_none() || covered != widget_monitor) {
            let level = if settings.widget_on_top { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal };
            let builder =
                overlay(WIDGET_TITLE).with_inner_size(size).with_position(self.widget_start).with_window_level(level);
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
            platform::show_menu(&self.menu, &[WIDGET_TITLE]);
        }
        ctx.request_repaint_after(Duration::from_millis(250));
    }

    fn ui(&mut self, _: &mut egui::Ui, _: &mut eframe::Frame) {}

    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }
}

pub fn run(shared: Arc<Shared>) -> eframe::Result {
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
