//! Pulso: a PC monitor with a panel, a floating widget and a taskbar strip.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(target_os = "macos")]
mod app;
#[cfg(windows)]
mod background;
mod charts;
mod guard;
mod icon;
#[cfg(windows)]
mod link;
#[cfg_attr(windows, path = "metrics/windows.rs")]
#[cfg_attr(target_os = "macos", path = "metrics/macos.rs")]
mod metrics;
mod model;
mod overlay;
mod panel;
#[cfg(windows)]
mod panel_app;
#[cfg_attr(windows, path = "platform/windows.rs")]
#[cfg_attr(target_os = "macos", path = "platform/macos.rs")]
mod platform;
#[cfg(windows)]
mod raster;
mod sampling;
mod theme;
#[cfg(windows)]
mod update;

use model::{Settings, Shared};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "prueba")]
use std::time::Duration;

/// Set by the overlays; whoever owns the menu shows it.
pub static MENU_REQUEST: AtomicBool = AtomicBool::new(false);
static QUIT: AtomicBool = AtomicBool::new(false);

const WIDGET_TITLE: &str = "Pulso widget";
#[cfg(windows)]
const STRIP_TITLE: &str = "Pulso barra";

#[cfg(feature = "prueba")]
fn testing(what: &str) -> bool {
    std::env::var("PULSO_PRUEBA").is_ok_and(|v| v == what)
}

/// Test builds only: asks for a new frame at once, as a mouse that never stops would.
fn provoke(_ctx: &eframe::egui::Context) {
    #[cfg(feature = "prueba")]
    if testing("repintar") {
        _ctx.request_repaint();
    }
}

/// Test builds only: failures the guard has to stop.
#[cfg(feature = "prueba")]
fn misbehave(part: &str) {
    let testing = |what: &str| testing(&format!("{part}{what}"));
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
    #[cfg(windows)]
    platform::dpi_aware();
    #[cfg(windows)]
    if std::env::args().any(|a| a == link::PANEL_ARG) {
        return panel_app::run();
    }
    let shared = Arc::new(Shared::new(Settings::load()));
    let s = shared.clone();
    if !platform::single_instance(move || s.open_panel()) {
        return Ok(());
    }
    guard::start(shared.clone(), false, || QUIT.store(true, Ordering::Relaxed));
    #[cfg(windows)]
    update::start(shared.clone(), || QUIT.store(true, Ordering::Relaxed));
    #[cfg(feature = "prueba")]
    misbehave("");
    if !std::env::args().any(|a| a == "--segundo-plano") {
        shared.open_panel();
    }
    #[cfg(windows)]
    {
        background::run(shared);
        Ok(())
    }
    #[cfg(target_os = "macos")]
    app::run(shared)
}
