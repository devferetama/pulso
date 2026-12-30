//! Windows: the process that only shows the panel. It ends when the panel is closed.
use crate::link::{FromPanel, ToPanel, say};
use crate::model::{History, Settings, Shared};
use crate::{guard, panel, platform, provoke, theme, update};
use eframe::egui;
use std::io::BufRead;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

struct PanelApp {
    shared: Arc<Shared>,
    state: panel::PanelState,
    pace: guard::Pace,
}

impl eframe::App for PanelApp {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.pace.wait();
        provoke(ui.ctx());
        panel::show(ui, &self.shared, &mut self.state);
        if !self.shared.panel_open.load(Ordering::Relaxed) {
            say(&FromPanel::Closing);
        }
    }
}

fn apply(shared: &Shared, message: ToPanel) {
    guard::follow(message.light, message.last_closed);
    guard::set_own_gpu(message.gpu);
    update::set_ready(message.update);
    if let Some(s) = message.settings {
        // Not `edit`: that would send them back.
        *shared.settings.lock().unwrap() = s;
    }
    let first = message.history.is_some();
    if let Some(h) = message.history {
        *shared.history.lock().unwrap() = History::import(h);
    }
    if let Some(s) = message.snap {
        // The first one is already part of the history.
        if !first {
            shared.history.lock().unwrap().push(&s);
        }
        *shared.snap.lock().unwrap() = s;
    }
    if message.focus {
        shared.focus_panel.store(true, Ordering::Relaxed);
        // A minimized window is not painted, so it cannot restore itself.
        platform::unminimize("Pulso");
    }
}

fn next() -> Option<ToPanel> {
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(n) if n > 0 => Some(serde_json::from_str(&line).unwrap_or_default()),
        _ => None,
    }
}

/// Test builds only: opens on the second screen without taking the focus.
fn quiet() -> bool {
    cfg!(feature = "prueba") && std::env::var_os("PULSO_SIN_FOCO").is_some()
}

pub fn run() -> eframe::Result {
    let shared = Arc::new(Shared::new(Settings::default()));
    let _ = shared.on_edit.set(Box::new(|s| say(&FromPanel::Settings(s.clone()))));
    // Without the background process there is nothing to show.
    let Some(first) = next() else { return Ok(()) };
    apply(&shared, first);
    shared.panel_open.store(true, Ordering::Relaxed);
    shared.focus_panel.store(!quiet(), Ordering::Relaxed);
    guard::start(shared.clone(), true, || std::process::exit(1));
    #[cfg(feature = "prueba")]
    {
        crate::misbehave("panel-");
        let s = shared.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(3));
            if crate::testing("panel-ajuste") {
                s.edit(|s| s.widget = false);
            }
        });
    }

    let ctx: Arc<OnceLock<egui::Context>> = Default::default();
    let (s, c) = (shared.clone(), ctx.clone());
    std::thread::spawn(move || {
        while let Some(message) = next() {
            apply(&s, message);
            if let Some(ctx) = c.get() {
                ctx.request_repaint();
            }
        }
        // The background process ended: this one goes with it.
        if let Some(ctx) = c.get() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            ctx.request_repaint();
        }
        std::thread::sleep(Duration::from_secs(1));
        std::process::exit(0);
    });

    let mut viewport = panel::window();
    if quiet() {
        viewport = viewport.with_active(false).with_position([1960.0, 60.0]);
    }
    let options = eframe::NativeOptions { viewport, persist_window: false, ..Default::default() };
    let app = move |cc: &eframe::CreationContext| -> Result<Box<dyn eframe::App>, _> {
        theme::install(&cc.egui_ctx);
        let _ = ctx.set(cc.egui_ctx.clone());
        Ok(Box::new(PanelApp { shared, state: Default::default(), pace: Default::default() }))
    };
    let result = eframe::run_native("Pulso", options, Box::new(app));
    if let Err(e) = &result {
        guard::report(&format!("no pudo dibujar su ventana: {e}"));
    }
    result
}
