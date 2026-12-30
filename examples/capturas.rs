//! Renders the real interface with invented data and saves it as PNG, for the download page.
//! `cargo run --release --example capturas -- <folder>`
#![allow(dead_code)]
#[path = "../src/charts.rs"]
mod charts;
#[allow(dead_code)]
#[path = "../src/guard.rs"]
mod guard;
#[path = "../src/icon.rs"]
mod icon;
#[path = "../src/model.rs"]
mod model;
#[path = "../src/overlay.rs"]
mod overlay;
#[path = "../src/panel.rs"]
mod panel;
#[cfg_attr(windows, path = "../src/platform/windows.rs")]
#[cfg_attr(target_os = "macos", path = "../src/platform/macos.rs")]
mod platform;
#[allow(dead_code)]
#[path = "../src/sampling.rs"]
mod sampling;
#[path = "../src/theme.rs"]
mod theme;
#[cfg(windows)]
#[allow(dead_code)]
#[path = "../src/update.rs"]
mod update;

use eframe::egui::{self, ViewportBuilder, vec2};
use model::*;
use std::sync::atomic::AtomicBool;

/// Used by the overlays in the real app.
const WIDGET_TITLE: &str = "Pulso widget";
static MENU_REQUEST: AtomicBool = AtomicBool::new(false);
const GB: u64 = 1 << 30;

/// A smooth wave with a couple of bursts, always the same.
fn wave(t: f32, phase: f32) -> f32 {
    let burst = |at: f32, w: f32| (-((t - at) / w).powi(2)).exp();
    0.5 + 0.18 * (t * 0.45 + phase).sin()
        + 0.10 * (t * 1.3 + phase * 2.0).sin()
        + 0.35 * burst(18.0 + phase * 3.0, 3.0)
        + 0.25 * burst(43.0 - phase * 2.0, 5.0)
}

fn snapshot(t: f32) -> Snapshot {
    let proc = |name: &str, cpu: f32, mem: u64, gpu: f32| Proc {
        name: name.into(),
        pids: vec![1],
        cpu,
        mem: mem << 20,
        gpu,
        ..Default::default()
    };
    let disk = |index, letters: &str, model: &str, active, temp| Disk {
        index,
        letters: letters.into(),
        model: model.into(),
        active,
        read_bps: 46e6 * wave(t, 1.0) as f64,
        write_bps: 21e6 * wave(t, 2.6) as f64,
        temp: Some(temp),
    };
    let volume = |mount: &str, label: &str, total: u64, free: u64| Volume {
        mount: mount.into(),
        label: label.into(),
        total: total * GB,
        free: free * GB,
    };
    Snapshot {
        cpu_name: "Procesador de 16 hilos".into(),
        cpu: 46.0 * wave(t, 0.3),
        cores: (0..16).map(|i| 8.0 + 62.0 * wave(t + i as f32 * 2.7, i as f32 * 0.7).min(1.2)).collect(),
        cpu_ghz: 4.72,
        threads: 3184,
        process_count: 214,
        mem_used: (GB as f32 * (13.2 + 1.6 * wave(t * 0.25, 0.0))) as u64,
        mem_total: 32 * GB,
        commit_used: 19 * GB,
        commit_limit: 48 * GB,
        gpu: Some(Gpu {
            name: "Tarjeta gráfica".into(),
            load: 74.0 * wave(t, 1.4).min(1.25),
            mem_used: 6 * GB,
            mem_total: 16 * GB,
            temp: Some(58.0),
            hotspot: Some(71.0),
            power_w: Some(164.0),
            fan_rpm: Some(1240.0),
            clock_mhz: Some(2385.0),
        }),
        disks: vec![disk(0, "C:", "SSD NVMe 1 TB", 12.0, 41.0), disk(1, "D:", "Disco 2 TB", 3.0, 33.0)],
        volumes: vec![volume("C:", "", 930, 412), volume("D:", "Juegos", 1860, 540), volume("E:", "Fotos", 930, 702)],
        net_name: "Ethernet".into(),
        down_bps: 38e6 * wave(t, 0.9) as f64,
        up_bps: 7e6 * wave(t, 2.0) as f64,
        down_total: 3 * GB,
        up_total: GB / 2,
        ping_ms: Some(9.0),
        procs: vec![
            proc("juego.exe", 14.2, 5320, 61.0),
            proc("navegador.exe", 5.1, 2140, 4.0),
            proc("musica.exe", 1.8, 312, 0.5),
            proc("editor.exe", 1.2, 870, 0.8),
            proc("chat.exe", 0.9, 640, 0.6),
            proc("explorer.exe", 0.5, 184, 0.2),
            proc("pulso.exe", 0.2, 118, 0.3),
            proc("correo.exe", 0.1, 260, 0.0),
        ],
        uptime_s: 2 * 3600 + 14 * 60,
        ..Default::default()
    }
}

struct Demo {
    what: String,
    out: String,
    shared: Shared,
    panel: panel::PanelState,
    frame: u32,
}

impl eframe::App for Demo {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        match self.what.as_str() {
            "panel" => panel::show(ui, &self.shared, &mut self.panel),
            "widget" => overlay::widget(ui, &self.shared),
            _ => overlay::strip(ui, &self.shared, false, &Settings::default().strip_show),
        }
        self.frame += 1;
        if self.frame == 20 {
            let path = format!("{}/{}.png", self.out, self.what);
            let save = egui::ScreenshotCallback::new(move |image| {
                let file = std::fs::File::create(&path).unwrap();
                let mut e = png::Encoder::new(file, image.resolution()[0] as u32, image.resolution()[1] as u32);
                e.set_color(png::ColorType::Rgba);
                let bytes: Vec<u8> = image.pixels().iter().flat_map(|p| p.to_srgba_unmultiplied()).collect();
                e.write_header().unwrap().write_image_data(&bytes).unwrap();
                println!("{path} {:?}", image.resolution());
                std::process::exit(0);
            });
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Screenshot(save));
        }
        ui.ctx().request_repaint();
    }
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }
}

fn main() -> eframe::Result {
    let mut args = std::env::args().skip(1);
    let out = args.next().unwrap_or_else(|| "target".into());
    let Some(what) = args.next() else {
        // One process per picture: an event loop cannot be started twice.
        for what in ["panel", "widget", "strip"] {
            std::process::Command::new(std::env::current_exe().unwrap()).args([&out, what]).status().unwrap();
        }
        return Ok(());
    };
    let (size, zoom) = match what.as_str() {
        "panel" => (vec2(1240.0, 830.0), 1.3),
        "widget" => (overlay::WIDGET_SIZE, 3.0),
        _ => (vec2(overlay::strip_width(&snapshot(0.0), &Settings::default().strip_show), 48.0), 3.0),
    };
    let shared = Shared::new(Settings { widget_opacity: 1.0, ..Default::default() });
    for i in 0..61 {
        let s = snapshot(i as f32);
        shared.history.lock().unwrap().push(&s);
        *shared.snap.lock().unwrap() = s;
    }
    let viewport = ViewportBuilder::default()
        .with_title("Capturas")
        .with_inner_size(size * zoom)
        .with_position([0.0, 0.0])
        .with_decorations(false)
        .with_transparent(true);
    eframe::run_native(
        "capturas",
        eframe::NativeOptions { viewport, ..Default::default() },
        Box::new(move |cc| {
            theme::install(&cc.egui_ctx);
            cc.egui_ctx.set_zoom_factor(zoom);
            Ok(Box::new(Demo { what, out, shared, panel: Default::default(), frame: 0 }))
        }),
    )
}
