//! The main window: summary, processes and settings.
use crate::charts::{Chart, Line, chart, meter};
use crate::model::*;
use crate::overlay::{mem_pct, temp_color};
use crate::platform;
use crate::theme::*;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, Rect, RichText, ScrollArea, Sense, Stroke, Ui, ViewportBuilder,
    ViewportCommand, pos2, vec2,
};
use std::sync::atomic::Ordering;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Summary,
    Processes,
    Settings,
}

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    Name,
    Cpu,
    Mem,
    Gpu,
    Io,
}

pub struct PanelState {
    tab: Tab,
    window: usize,
    search: String,
    sort: Sort,
    /// Row order, kept still while the pointer is over the table.
    order: Vec<String>,
    kill: Option<Proc>,
    message: Option<String>,
    autostart: bool,
}

impl Default for PanelState {
    fn default() -> Self {
        Self {
            // Test builds can start in the settings, to photograph them.
            tab: if cfg!(feature = "prueba") && std::env::var_os("PULSO_AJUSTES").is_some() {
                Tab::Settings
            } else {
                Tab::Summary
            },
            window: 60,
            search: String::new(),
            sort: Sort::Cpu,
            order: Vec::new(),
            kill: None,
            message: None,
            autostart: platform::autostart(),
        }
    }
}

/// Things worth the user's attention right now.
pub fn alerts(s: &Snapshot) -> Vec<String> {
    let mut out = Vec::new();
    if crate::guard::last_closed() {
        out.push("La última vez Pulso se cerró por un problema; ahora funciona en modo liviano".to_owned());
    } else if crate::guard::light() {
        out.push("Modo liviano: Pulso estaba usando demasiado".to_owned());
    }
    #[cfg(windows)]
    if let Some(v) = crate::update::ready() {
        out.push(format!("Versión {v} lista: se instala al cerrar esta ventana"));
    }
    if let Some(t) = s.cpu_temp.filter(|t| *t >= 95.0) {
        out.push(format!("CPU a {t:.0} °C"));
    }
    if mem_pct(s) >= 90.0 {
        out.push(format!("RAM al {}", pct(mem_pct(s))));
    }
    if let Some(g) = &s.gpu {
        let hot = g.temp.unwrap_or(0.0);
        let spot = g.hotspot.unwrap_or(0.0);
        if hot >= 90.0 || spot >= 105.0 {
            out.push(format!("GPU a {:.0} °C", hot.max(spot)));
        }
    }
    for d in &s.disks {
        if let Some(t) = d.temp.filter(|t| *t >= 70.0) {
            out.push(format!("{} a {t:.0} °C", format!("Disco {}", d.letters).trim_end()));
        }
    }
    for v in &s.volumes {
        if v.total > 0 && (v.free as f64) < v.total as f64 * 0.1 {
            out.push(format!("{} con {} libres", v.mount, bytes(v.free as f64)));
        }
    }
    out
}

pub fn window() -> ViewportBuilder {
    // Centred in the space left by the taskbar, and never larger than it.
    let ([l, t, r, b], scale) = platform::work_area();
    let area = [l, t, r, b].map(|v| v as f32 / scale);
    let (room_x, room_y) = (area[2] - area[0], area[3] - area[1]);
    let (w, h) = (room_x.min(1240.0), (room_y - 16.0).min(800.0));
    ViewportBuilder::default()
        .with_title("Pulso")
        .with_position([area[0] + (room_x - w) / 2.0, area[1] + (room_y - h) / 2.0])
        .with_icon(egui::IconData { rgba: crate::icon::rgba(64), width: 64, height: 64 })
        .with_inner_size([w, h])
        .with_min_inner_size([420.0, 420.0])
        // macOS keeps its three buttons, drawn over our own top bar.
        .with_fullsize_content_view(true)
        .with_titlebar_shown(false)
        .with_title_shown(false)
}

pub fn show(ui: &mut Ui, shared: &Shared, st: &mut PanelState) {
    if ui.input(|i| i.viewport().close_requested()) {
        shared.panel_open.store(false, Ordering::Relaxed);
        ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
        return;
    }
    if shared.focus_panel.swap(false, Ordering::Relaxed) {
        ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(false));
        ui.ctx().send_viewport_cmd(ViewportCommand::Focus);
    }
    let snap = shared.snap.lock().unwrap().clone();
    platform::embed_title_bar("Pulso", BAR);
    egui::CentralPanel::default().frame(egui::Frame::new().fill(PAGE)).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let wide = top_bar(ui, &snap, st);
        let side = if ui.available_width() < 600.0 { 10 } else { 16 };
        let margin = egui::Margin { left: side, right: side, top: 4, bottom: side };
        egui::Frame::new().inner_margin(margin).show(ui, |ui| {
            // Narrow windows move the status and the time range to a second line.
            if !wide {
                let size = vec2(ui.available_width(), 38.0);
                let uptime = size.x >= 600.0;
                let row = egui::Layout::left_to_right(egui::Align::Center);
                ui.allocate_ui_with_layout(size, row, |ui| status(ui, &snap, st, uptime));
                ui.add_space(8.0);
            }
            match st.tab {
                Tab::Summary => {
                    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| summary(ui, shared, &snap, st.window));
                }
                Tab::Processes => processes(ui, &snap, st),
                Tab::Settings => {
                    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| settings(ui, shared, st));
                }
            }
        });
    });
    confirm_kill(ui, st);
}

fn segmented<T: Copy + PartialEq>(ui: &mut Ui, value: &mut T, options: &[(T, &str)], fill: Color32) {
    // A known height, so that the row centres it like the text beside it.
    let layout = *ui.layout();
    ui.allocate_ui_with_layout(vec2(0.0, 34.0), layout, |ui| {
        egui::Frame::new().fill(fill).corner_radius(10).inner_margin(3).show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            // `horizontal` centres a row of this height and only then grows downwards.
            ui.spacing_mut().interact_size.y = 28.0;
            ui.horizontal(|ui| {
                // Right-to-left layouts place the first item last; keep the reading order.
                let mut options = options.to_vec();
                if ui.layout().prefer_right_to_left() {
                    options.reverse();
                }
                for (v, label) in options {
                    let on = *value == v;
                    let text = RichText::new(label).size(13.5).color(if on { INK } else { MUTED });
                    let b = egui::Button::new(text)
                        .min_size(vec2(0.0, 28.0))
                        .fill(if on { RAISED } else { Color32::TRANSPARENT })
                        .stroke(Stroke::NONE)
                        .corner_radius(8);
                    if ui.add(b).clicked() {
                        *value = v;
                    }
                }
            });
        });
    });
}

const BAR: f32 = 44.0;
/// Room for our window buttons on the right (Windows) or the system's on the left (macOS).
const BUTTON: f32 = 46.0;
const RIGHT: f32 = if cfg!(windows) { BUTTON * 3.0 + 8.0 } else { 16.0 };
const LEFT: f32 = if cfg!(windows) { 14.0 } else { 80.0 };

/// The app's own title bar: name, tabs, status and window buttons in one strip with no edges.
/// Returns whether the status fitted in it.
fn top_bar(ui: &mut Ui, s: &Snapshot, st: &mut PanelState) -> bool {
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), BAR), Sense::hover());
    // Registered first, so everything placed on top of it wins the click.
    let drag = ui.interact(bar, ui.scope_id().with("bar"), Sense::click_and_drag());
    if drag.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
    let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
    if drag.double_clicked() {
        ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    }

    let wide = bar.width() >= 1000.0;
    let inner = Rect::from_min_max(bar.min + vec2(LEFT, 0.0), bar.max - vec2(RIGHT, 0.0));
    let layout = egui::Layout::left_to_right(egui::Align::Center);
    let mut row = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(layout));
    let (mark, _) = row.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
    let line = crate::icon::PULSE.map(|(x, y)| mark.min + vec2(x, y) * 20.0 - vec2(0.0, 0.5));
    row.painter().line(line.to_vec(), Stroke::new(2.0, CPU));
    if bar.width() >= 560.0 {
        row.label(RichText::new("Pulso").font(bold(14.5)));
        row.add_space(8.0);
    }
    let tabs = [(Tab::Summary, "Resumen"), (Tab::Processes, "Procesos"), (Tab::Settings, "Ajustes")];
    segmented(&mut row, &mut st.tab, &tabs, Color32::TRANSPARENT);
    if wide {
        row.add_space(8.0);
        status(&mut row, s, st, bar.width() >= 1120.0);
    }
    #[cfg(windows)]
    window_buttons(ui, bar, maximized);
    wide
}

/// Minimize, maximize and close, flush with the top right corner like native ones.
#[cfg(windows)]
fn window_buttons(ui: &mut Ui, bar: Rect, maximized: bool) {
    for i in 0..3 {
        let left = bar.right() - BUTTON * (3 - i) as f32;
        let r = Rect::from_min_size(pos2(left, bar.top()), vec2(BUTTON, 34.0));
        let resp = ui.interact(r, ui.scope_id().with(("window", i)), Sense::click());
        let mut hover = resp.hovered();
        if i == 1 {
            // Windows owns this one, so that pointing at it offers the snap layouts.
            platform::set_maximize_button(r * ui.ctx().pixels_per_point());
            hover |= platform::maximize_hovered();
        }
        let close = i == 2;
        if hover {
            let fill = if close { Color32::from_rgb(196, 43, 28) } else { Color32::from_white_alpha(22) };
            ui.painter().rect_filled(r, 0.0, fill);
        }
        let stroke = Stroke::new(1.0, if hover { INK } else { MUTED });
        let c = ui.painter();
        let c = pos2(c.round_to_pixel_center(r.center().x), c.round_to_pixel_center(r.center().y));
        let p = ui.painter();
        let square = |at: egui::Pos2, size: f32| {
            p.rect_stroke(Rect::from_center_size(at, vec2(size, size)), 1.5, stroke, egui::StrokeKind::Middle);
        };
        match i {
            0 => drop(p.line_segment([c - vec2(5.0, 0.0), c + vec2(5.0, 0.0)], stroke)),
            1 if maximized => {
                square(c + vec2(-1.0, 1.0), 8.0);
                p.line(vec![c + vec2(-2.0, -5.0), c + vec2(5.0, -5.0), c + vec2(5.0, 2.0)], stroke);
            }
            1 => square(c, 10.0),
            _ => {
                p.line_segment([c - vec2(5.0, 5.0), c + vec2(5.0, 5.0)], stroke);
                p.line_segment([c + vec2(-5.0, 5.0), c + vec2(5.0, -5.0)], stroke);
            }
        }
        if resp.clicked() {
            ui.ctx().send_viewport_cmd(match i {
                0 => ViewportCommand::Minimized(true),
                1 => ViewportCommand::Maximized(!maximized),
                _ => ViewportCommand::Close,
            });
        }
    }
}

/// The alert summary, the time the PC has been on and, in the summary, the time range.
fn status(ui: &mut Ui, s: &Snapshot, st: &mut PanelState, uptime: bool) {
    let ranges = st.tab == Tab::Summary;
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if ranges {
            let ranges = [(60, "1 min"), (300, "5 min"), (900, "15 min"), (3600, "1 h")];
            segmented(ui, &mut st.window, &ranges, CARD);
            ui.add_space(8.0);
        }
        if uptime {
            ui.label(RichText::new(format!("Encendido hace {}", duration(s.uptime_s))).size(13.0).color(MUTED));
            ui.add_space(8.0);
        }
        // The status takes what is left and is cut with an ellipsis if needed.
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            let found = alerts(s);
            let (color, text) = match found.first() {
                None => (GOOD, "Todo en orden".to_owned()),
                Some(a) if found.len() == 1 => (WARN, a.clone()),
                Some(a) => (WARN, format!("{a} y {} más", found.len() - 1)),
            };
            let (r, _) = ui.allocate_exact_size(vec2(10.0, 20.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 4.5, color);
            let label = ui.add(egui::Label::new(RichText::new(text).size(13.5)).truncate());
            if !found.is_empty() {
                label.on_hover_text(found.join("\n"));
            }
        });
    });
}

/// Paints a card and returns the area inside its padding.
fn card(ui: &Ui, r: Rect) -> Rect {
    ui.painter().rect_filled(r, CornerRadius::same(14), CARD);
    r.shrink(16.0)
}

fn title(ui: &Ui, r: Rect, text: &str, detail: &str) {
    let t = ui.painter().text(r.left_top(), Align2::LEFT_TOP, text, bold(14.0), INK);
    let room = r.right() - t.right() - 12.0;
    let g = clipped(ui, detail, 12.0, MUTED, room);
    ui.painter().galley(pos2(r.right() - g.size().x, r.top() + 2.0), g, MUTED);
}

/// One line of text, cut with an ellipsis when it does not fit.
fn clipped(ui: &Ui, text: &str, size: f32, color: Color32, width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font(size), color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(0.0));
    ui.painter().layout_job(job)
}

fn legend(ui: &Ui, at: egui::Pos2, name: &str, value: String, color: Color32) -> f32 {
    let p = ui.painter();
    p.circle_filled(at + vec2(4.0, 0.0), 4.0, color);
    let n = p.text(at + vec2(13.0, 0.0), Align2::LEFT_CENTER, name, font(12.5), MUTED);
    p.text(pos2(n.right() + 6.0, at.y), Align2::LEFT_CENTER, value, bold(15.0), INK).right()
}

/// What the second memory figure means on each system.
const COMMIT: &str = if cfg!(windows) { "Comprometida" } else { "Intercambio" };

/// macOS does not report GPU use per process.
const GPU_COLUMN: bool = cfg!(windows);
const SYSTEM: &str = if cfg!(windows) { "Windows" } else { "macOS" };

const GAP: f32 = 12.0;
const VOLUME_ROW: f32 = 38.0;
const SENSOR_ROW: f32 = 22.0;
const PROCESS_ROW: f32 = 25.0;
/// Card padding plus its title.
const CARD_CHROME: f32 = 32.0 + 28.0;

/// Places cards of the given natural heights in 1 to 3 columns.
/// Rows stretch to fill a tall window; a short one scrolls instead of cutting content.
fn grid(origin: egui::Pos2, size: egui::Vec2, natural: &[f32]) -> (Vec<Rect>, f32) {
    let cols = if size.x >= 1040.0 {
        3
    } else if size.x >= 660.0 {
        2
    } else {
        1
    };
    // A last card alone in its row takes the full width.
    let rows: Vec<&[f32]> = natural.chunks(cols).collect();
    let heights: Vec<f32> = rows.iter().map(|r| r.iter().copied().fold(0.0, f32::max)).collect();
    let total: f32 = heights.iter().sum::<f32>() + GAP * (rows.len() - 1) as f32;
    let extra = ((size.y - total) / rows.len() as f32).max(0.0);
    let mut out = Vec::new();
    let mut y = origin.y;
    for (row, h) in rows.iter().zip(heights) {
        let n = row.len() as f32;
        let w = (size.x - GAP * (n - 1.0)) / n;
        for i in 0..row.len() {
            out.push(Rect::from_min_size(pos2(origin.x + i as f32 * (w + GAP), y), vec2(w, h + extra)));
        }
        y += h + extra + GAP;
    }
    (out, y - GAP - origin.y)
}

fn summary(ui: &mut Ui, shared: &Shared, s: &Snapshot, window: usize) {
    let sensor_rows = sensor_rows(s);
    let show = shared.settings.lock().unwrap().panel_show;
    let on = [show.cpu, show.gpu, show.mem, show.net, show.disk, show.cpu, show.disk, show.temps, show.procs];
    if !on.contains(&true) {
        ui.label(RichText::new("No hay nada elegido para el panel. Puedes cambiarlo en Ajustes.").color(MUTED));
        return;
    }
    let natural = [
        210.0,
        210.0,
        210.0,
        185.0,
        185.0,
        185.0,
        CARD_CHROME + VOLUME_ROW * s.volumes.len() as f32,
        CARD_CHROME + SENSOR_ROW * sensor_rows.len() as f32,
        CARD_CHROME + PROCESS_ROW * 7.0,
    ];
    let size = ui.available_size();
    let shown: Vec<f32> = natural.iter().zip(on).filter(|(_, on)| *on).map(|(h, _)| *h).collect();
    let (placed, height) = grid(ui.cursor().min, size, &shown);
    // The place of each card, or None if the user does not want it.
    let mut placed = placed.into_iter();
    let cards = on.map(|on| if on { placed.next() } else { None });
    ui.allocate_exact_size(vec2(size.x, height), Sense::hover());

    let hist = shared.history.lock().unwrap();
    // Glide between samples only while someone is looking and motion is visible.
    let gliding = !crate::guard::light() && window <= 300 && ui.input(|i| i.viewport().focused.unwrap_or(false));
    let phase = if gliding {
        ui.ctx().request_repaint_after(Duration::from_millis(if window == 60 { 33 } else { 100 }));
        hist.last_at.map_or(1.0, |t| t.elapsed().as_secs_f32().min(1.0))
    } else {
        1.0
    };
    // Two extra samples hide the seam at the left edge while gliding.
    let get = |series| hist.last(series, window + 2);
    let pushed = hist.pushed;
    let line = |name, color, series| Line { name, color, data: get(series) };

    // Row 1: the three big ones.
    let gpu = s.gpu.clone().unwrap_or_default();
    let gpu_detail = if s.gpu.is_some() { gpu.name.as_str() } else { "No detectada" };
    let mem_detail = format!("{} de {}", bytes(s.mem_used as f64), bytes(s.mem_total as f64));
    let big = [
        (
            "Procesador",
            s.cpu_name.as_str(),
            pct(s.cpu),
            [
                s.cpu_temp.map(|t| format!("{t:.0} °C")),
                (s.cpu_ghz > 0.0).then(|| format!("{} GHz", num(s.cpu_ghz as f64, 2))),
                Some(format!("{} procesos", s.process_count)),
                (s.threads > 0).then(|| format!("{} hilos", s.threads)),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("   "),
            line("CPU", CPU, Series::Cpu),
        ),
        (
            "Gráfica",
            gpu_detail,
            if s.gpu.is_some() { pct(gpu.load) } else { "–".into() },
            [
                gpu.temp.map(|t| format!("{t:.0} °C")),
                gpu.power_w.map(|w| format!("{w:.0} W")),
                (gpu.mem_total == 0 && gpu.mem_used > 0).then(|| format!("Memoria {}", bytes(gpu.mem_used as f64))),
                (gpu.mem_total > 0)
                    .then(|| format!("VRAM {} de {}", bytes(gpu.mem_used as f64), bytes(gpu.mem_total as f64))),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("   "),
            line("GPU", GPU, Series::Gpu),
        ),
        (
            "Memoria",
            mem_detail.as_str(),
            pct(mem_pct(s)),
            format!("{COMMIT} {} de {}", bytes(s.commit_used as f64), bytes(s.commit_limit as f64)),
            line("RAM", MEM, Series::Mem),
        ),
    ];
    for (r, (name, detail, value, note, data)) in cards[..3].iter().copied().zip(big) {
        let Some(r) = r else { continue };
        let r = card(ui, r);
        title(ui, r, name, detail);
        let v = ui.painter().text(r.left_top() + vec2(0.0, 22.0), Align2::LEFT_TOP, value, bold(34.0), INK);
        let g = clipped(ui, &note, 12.5, MUTED, r.right() - v.right() - 12.0);
        ui.painter().galley(pos2(v.right() + 12.0, v.bottom() - 25.0), g, MUTED);
        let plot = Rect::from_min_max(pos2(r.left(), v.bottom() + 10.0), r.max);
        chart(ui, plot, Chart { id: name, lines: vec![data], window, max: Some(100.0), format: pct, phase, pushed });
    }

    // Row 2: network, disk and cores.
    let ping = s.ping_ms.map(|p| format!("   Ping {p:.0} ms")).unwrap_or_default();
    let (read, write) = s.disks.iter().fold((0.0, 0.0), |a, d| (a.0 + d.read_bps, a.1 + d.write_bps));
    let pairs = [
        (
            "Red",
            format!("{}{ping}", s.net_name),
            [("Bajada", s.down_bps, DOWN, Series::Down), ("Subida", s.up_bps, UP, Series::Up)],
        ),
        (
            "Discos",
            s.disks
                .iter()
                .filter(|d| !d.active.is_nan())
                .map(|d| format!("{} {}", d.letters, pct(d.active)))
                .collect::<Vec<_>>()
                .join("   "),
            [("Lectura", read, READ, Series::Read), ("Escritura", write, WRITE, Series::Write)],
        ),
    ];
    for (r, (name, detail, two)) in cards[3..5].iter().copied().zip(pairs) {
        let Some(r) = r else { continue };
        let r = card(ui, r);
        title(ui, r, name, &detail);
        let mut lines = Vec::new();
        for (i, (label, v, color, series)) in two.into_iter().enumerate() {
            legend(ui, r.left_top() + vec2(i as f32 * r.width() / 2.0, 34.0), label, rate(v as f32), color);
            lines.push(line(label, color, series));
        }
        let plot = Rect::from_min_max(r.min + vec2(0.0, 54.0), r.max);
        chart(ui, plot, Chart { id: name, lines, window, max: None, format: rate, phase, pushed });
    }
    drop(hist);
    if let Some(r) = cards[5] {
        cores(ui, r, s);
    }

    // Row 3: space, sensors and heaviest processes.
    if let Some(r) = cards[6] {
        volumes(ui, r, s);
    }
    if let Some(r) = cards[7] {
        sensors(ui, r, sensor_rows);
    }
    if let Some(r) = cards[8] {
        top_processes(ui, r, s);
    }
}

fn cores(ui: &mut Ui, r: Rect, s: &Snapshot) {
    let r = card(ui, r);
    let busy = s.cores.iter().filter(|c| **c >= 50.0).count();
    title(ui, r, "Hilos del procesador", &format!("{busy} de {} sobre 50%", s.cores.len()));
    let n = s.cores.len().max(1) as f32;
    let plot = Rect::from_min_max(r.min + vec2(0.0, 34.0), r.max - vec2(0.0, 16.0));
    let step = plot.width() / n;
    let w = (step - 3.0).clamp(2.0, 22.0);
    for (i, &v) in s.cores.iter().enumerate() {
        let x = plot.left() + step * (i as f32 + 0.5);
        let track = Rect::from_center_size(pos2(x, plot.center().y), vec2(w, plot.height()));
        // Animating only while focused keeps a panel left open in the background cheap.
        let time = if ui.input(|i| i.viewport().focused.unwrap_or(false)) { 0.3 } else { 0.0 };
        let shown = ui.ctx().animate_value_with_time(ui.scope_id().with(("core", i)), v, time).clamp(0.0, 100.0);
        let p = ui.painter();
        p.rect_filled(track, 4.0, CPU.gamma_multiply(0.14));
        let bar = Rect::from_min_max(pos2(track.left(), track.bottom() - track.height() * shown / 100.0), track.max);
        p.rect_filled(bar, CornerRadius { nw: 4, ne: 4, sw: 2, se: 2 }, CPU);
        if i % 2 == 0 {
            p.text(pos2(x, r.bottom()), Align2::CENTER_BOTTOM, i, font(10.5), MUTED);
        }
        ui.interact(track.expand2(vec2(1.5, 0.0)), ui.scope_id().with(("hit", i)), Sense::hover())
            .on_hover_text(format!("Hilo {i}: {}", pct(v)));
    }
}

fn volumes(ui: &Ui, r: Rect, s: &Snapshot) {
    let r = card(ui, r);
    title(ui, r, "Almacenamiento", "espacio usado");
    for (i, v) in s.volumes.iter().enumerate() {
        let row = Rect::from_min_size(r.min + vec2(0.0, 28.0 + i as f32 * VOLUME_ROW), vec2(r.width(), VOLUME_ROW));
        let used = if v.total > 0 { 1.0 - v.free as f32 / v.total as f32 } else { 0.0 };
        let name = format!("{} {}", v.mount.trim_end_matches('\\'), v.label);
        let g = clipped(ui, &name, 13.0, INK, row.width() * 0.5);
        let p = ui.painter();
        p.galley(row.min, g, INK);
        let low = used >= 0.9;
        let free = format!("{}{} libres", if low { "Poco espacio: " } else { "" }, bytes(v.free as f64));
        p.text(row.right_top() + vec2(0.0, 1.0), Align2::RIGHT_TOP, free, font(12.0), MUTED);
        let bar = Rect::from_min_size(row.min + vec2(0.0, 22.0), vec2(row.width(), 7.0));
        meter(p, bar, used, if low { WARN } else { MEM });
    }
}

/// Name, value and value colour.
type SensorRow = (String, String, Color32);

fn sensor_rows(s: &Snapshot) -> Vec<SensorRow> {
    let mut rows: Vec<SensorRow> = Vec::new();
    if let Some(t) = s.cpu_temp {
        let color = match temp_color(t) {
            MUTED => INK,
            c => c,
        };
        rows.push(("CPU".into(), format!("{t:.0} °C"), color));
    }
    if let Some(g) = &s.gpu {
        let mut add = |n: &str, v: Option<String>, c| {
            if let Some(v) = v {
                rows.push((n.into(), v, c));
            }
        };
        let tc = |t: Option<f32>| match t.map_or(MUTED, temp_color) {
            MUTED => INK,
            c => c,
        };
        add("GPU", g.temp.map(|t| format!("{t:.0} °C")), tc(g.temp));
        // The hotspot normally runs hotter, so it is judged 10 °C later.
        add("GPU, punto más caliente", g.hotspot.map(|t| format!("{t:.0} °C")), tc(g.hotspot.map(|t| t - 10.0)));
        add("GPU, ventilador", g.fan_rpm.map(|v| if v < 1.0 { "Detenido".into() } else { format!("{v:.0} rpm") }), INK);
        add("GPU, reloj", g.clock_mhz.map(|v| format!("{v:.0} MHz")), INK);
    }
    for d in &s.disks {
        if let Some(t) = d.temp {
            let c = if t >= 70.0 { WARN } else { INK };
            let name = if d.model.is_empty() { format!("Disco {}", d.index) } else { d.model.clone() };
            rows.push((format!("{} {name}", d.letters).trim().to_owned(), format!("{t:.0} °C"), c));
        }
    }
    let total = format!("{} / {}", bytes(s.down_total as f64), bytes(s.up_total as f64));
    rows.push(("Bajado / subido con Pulso abierto".into(), total, INK));
    if !s.net_ip.is_empty() {
        rows.push(("IP local".into(), s.net_ip.clone(), INK));
    }
    rows
}

fn sensors(ui: &Ui, r: Rect, rows: Vec<SensorRow>) {
    let r = card(ui, r);
    title(ui, r, "Sensores", "");
    for (i, (name, value, color)) in rows.into_iter().enumerate() {
        let row = Rect::from_min_size(r.min + vec2(0.0, 28.0 + i as f32 * SENSOR_ROW), vec2(r.width(), SENSOR_ROW));
        let v = ui.painter().text(row.right_center(), Align2::RIGHT_CENTER, value, bold(13.0), color);
        let g = clipped(ui, &name, 13.0, MUTED, v.left() - row.left() - 10.0);
        ui.painter().galley(pos2(row.left(), row.center().y - g.size().y / 2.0), g, MUTED);
    }
}

fn top_processes(ui: &mut Ui, r: Rect, s: &Snapshot) {
    let r = card(ui, r);
    title(ui, r, "Lo que más consume", "CPU  /  RAM");
    let mut procs: Vec<&Proc> = s.procs.iter().collect();
    procs.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then(b.mem.cmp(&a.mem)));
    let area = Rect::from_min_max(r.min + vec2(0.0, 28.0), r.max);
    let row_h = PROCESS_ROW;
    let count = (area.height() / row_h) as usize;
    let top = procs.first().map_or(1.0, |p| p.cpu).max(1.0);
    for (i, p) in procs.into_iter().take(count).enumerate() {
        let row = Rect::from_min_size(area.min + vec2(0.0, i as f32 * row_h), vec2(area.width(), row_h));
        let g = clipped(ui, &p.name, 13.0, INK, row.width() * 0.46);
        let h = g.size().y;
        let paint = ui.painter();
        paint.galley(pos2(row.left(), row.center().y - h / 2.0), g, INK);
        let x = row.left() + row.width() * 0.5;
        let bar = Rect::from_min_size(pos2(x, row.center().y - 3.0), vec2(row.width() * 0.16, 6.0));
        meter(paint, bar, p.cpu / top, CPU);
        let cpu = format!("{}%", num(p.cpu as f64, 1));
        paint.text(pos2(row.right() - 68.0, row.center().y), Align2::RIGHT_CENTER, cpu, font(12.5), INK);
        paint.text(row.right_center(), Align2::RIGHT_CENTER, bytes(p.mem as f64), font(12.5), MUTED);
    }
}

fn processes(ui: &mut Ui, s: &Snapshot, st: &mut PanelState) {
    ui.horizontal(|ui| {
        let hint = RichText::new("Buscar proceso").color(MUTED);
        ui.add(
            egui::TextEdit::singleline(&mut st.search)
                .hint_text(hint)
                .desired_width(260.0_f32.min(ui.available_width() * 0.5))
                .margin(vec2(10.0, 7.0)),
        );
        let count = format!("{} programas, {} procesos", s.procs.len(), s.process_count);
        ui.add(egui::Label::new(RichText::new(count).color(MUTED)).truncate());
    });
    if let Some(m) = &st.message {
        ui.label(m);
    }
    ui.add_space(8.0);
    let full = card(ui, ui.available_rect_before_wrap());
    let w = full.width();
    // Narrow windows keep the columns that fit.
    let shown = if w >= 640.0 && GPU_COLUMN {
        4
    } else if w >= 480.0 {
        3
    } else {
        2
    };
    let edges: [f32; 5] = match shown {
        4 => [0.0, 0.50, 0.62, 0.72, 0.86],
        3 => [0.0, 0.54, 0.70, 0.82, 1.0],
        _ => [0.0, 0.56, 0.78, 1.0, 1.0],
    };
    // Right edge of each numeric column.
    let col = |i: usize| full.left() + w * edges[i];
    let heads =
        [(Sort::Name, "Programa"), (Sort::Cpu, "CPU"), (Sort::Mem, "RAM"), (Sort::Gpu, "GPU"), (Sort::Io, "E/S")];
    let heads = heads.into_iter().filter(|(key, _)| GPU_COLUMN || *key != Sort::Gpu);
    for (i, (key, label)) in heads.take(shown + 1).enumerate() {
        let on = st.sort == key;
        let align = if i == 0 { Align2::LEFT_TOP } else { Align2::RIGHT_TOP };
        let t = ui.painter().text(pos2(col(i), full.top()), align, label, bold(13.0), if on { INK } else { MUTED });
        if on {
            // A small arrow under the active column.
            let c = pos2(t.center().x, t.bottom() + 4.0);
            let arrow = vec![c + vec2(-4.0, -2.0), c + vec2(4.0, -2.0), c + vec2(0.0, 2.5)];
            ui.painter().add(egui::Shape::convex_polygon(arrow, CPU, Stroke::NONE));
        }
        let hit = ui.interact(t.expand(6.0), ui.scope_id().with(("head", i)), Sense::click());
        if hit.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            st.sort = key;
            st.order.clear();
        }
    }
    let body = Rect::from_min_max(full.min + vec2(0.0, 28.0), full.max);
    let query = st.search.to_lowercase();
    let mut list: Vec<&Proc> = s.procs.iter().filter(|p| p.name.to_lowercase().contains(&query)).collect();
    list.sort_by(|a, b| {
        let by = match st.sort {
            Sort::Name => std::cmp::Ordering::Equal,
            Sort::Cpu => b.cpu.total_cmp(&a.cpu),
            Sort::Mem => b.mem.cmp(&a.mem),
            Sort::Gpu => b.gpu.total_cmp(&a.gpu),
            Sort::Io => b.io_bps.total_cmp(&a.io_bps),
        };
        by.then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    if ui.rect_contains_pointer(body) && !st.order.is_empty() {
        let rank: std::collections::HashMap<&str, usize> =
            st.order.iter().enumerate().map(|(i, n)| (n.as_str(), i)).collect();
        list.sort_by_key(|p| rank.get(p.name.as_str()).copied().unwrap_or(usize::MAX));
    } else {
        st.order = list.iter().map(|p| p.name.clone()).collect();
    }

    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body));
    child.spacing_mut().item_spacing.y = 0.0;
    if list.is_empty() {
        child.label(RichText::new("Ningún proceso coincide con la búsqueda.").color(MUTED));
    }
    ScrollArea::vertical().auto_shrink(false).show_rows(&mut child, 30.0, list.len(), |ui, range| {
        for p in &list[range] {
            let (row, _) = ui.allocate_exact_size(vec2(w, 30.0), Sense::hover());
            let hovered = ui.rect_contains_pointer(row);
            if hovered {
                ui.painter().rect_filled(row.expand2(vec2(8.0, 0.0)), 6.0, RAISED);
            }
            let name = if p.pids.len() > 1 { format!("{}  ({})", p.name, p.pids.len()) } else { p.name.clone() };
            let g = clipped(ui, &name, 13.5, INK, w * edges[1] - 84.0);
            ui.painter().galley(pos2(row.left(), row.center().y - g.size().y / 2.0), g, INK);
            let cells = [
                (p.cpu >= 0.05, format!("{}%", num(p.cpu as f64, 1)), p.cpu / 25.0, CPU),
                (p.mem > 0, bytes(p.mem as f64), p.mem as f32 / s.mem_total.max(1) as f32 * 8.0, MEM),
                (p.gpu >= 0.05, format!("{}%", num(p.gpu as f64, 1)), p.gpu / 50.0, GPU),
                (p.io_bps >= 1024.0, rate(p.io_bps as f32), (p.io_bps / 100e6) as f32, READ),
            ];
            let cells = cells.into_iter().enumerate().filter(|(i, _)| GPU_COLUMN || *i != 2).map(|(_, c)| c);
            for (i, (some, text, heat, color)) in cells.take(shown).enumerate() {
                let right = pos2(col(i + 1), row.center().y);
                let cell =
                    Rect::from_min_max(pos2(right.x - 78.0, row.top() + 3.0), pos2(right.x + 8.0, row.bottom() - 3.0));
                ui.painter().rect_filled(cell, 5.0, color.gamma_multiply(heat.clamp(0.0, 1.0) * 0.5));
                let (text, c) = if some { (text, INK) } else { ("–".into(), MUTED) };
                ui.painter().text(right, Align2::RIGHT_CENTER, text, font(13.0), c);
            }
            if hovered {
                let b = Rect::from_min_max(
                    pos2(row.right() - 84.0, row.top() + 3.0),
                    pos2(row.right() - 6.0, row.bottom() - 3.0),
                );
                let button = egui::Button::new(RichText::new("Finalizar").size(12.5)).fill(LINE);
                if ui.put(b, button).clicked() {
                    st.kill = Some((*p).clone());
                }
            }
        }
    });
}

fn confirm_kill(ui: &mut Ui, st: &mut PanelState) {
    let Some(p) = st.kill.clone() else { return };
    let frame = egui::Frame::new().fill(RAISED).corner_radius(14).inner_margin(22).stroke(Stroke::new(1.0, LINE));
    let modal = egui::Modal::new(ui.scope_id().with("kill")).frame(frame).show(ui.ctx(), |ui| {
        ui.set_width(340.0);
        ui.label(RichText::new(format!("¿Finalizar {}?", p.name)).font(bold(17.0)));
        ui.add_space(6.0);
        let n = p.pids.len();
        let what = if n == 1 { "Se cerrará 1 proceso.".into() } else { format!("Se cerrarán sus {n} procesos.") };
        ui.label(RichText::new(format!("{what} Perderás lo que no hayas guardado ahí.")).color(MUTED));
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            if ui
                .add(
                    egui::Button::new(RichText::new("Finalizar").color(Color32::WHITE))
                        .fill(Color32::from_rgb(190, 48, 50)),
                )
                .clicked()
            {
                let failed = platform::kill(&p.pids);
                st.message = Some(match failed {
                    0 => format!("{} finalizado.", p.name),
                    f if f == n => format!("{SYSTEM} no permitió finalizar {}.", p.name),
                    f => format!("{}: {f} de {n} procesos no se pudieron finalizar.", p.name),
                });
                st.kill = None;
            }
            if ui.button("Cancelar").clicked() {
                st.kill = None;
            }
        });
    });
    if modal.should_close() {
        st.kill = None;
    }
}

/// One row per thing and one column per place. The last field of a column is whether it lists programs.
fn what_to_show(ui: &mut Ui, columns: &mut [(&str, &mut Show, bool)]) {
    type Field = fn(&mut Show) -> &mut bool;
    let rows: [(&str, Field); 7] = [
        ("Procesador", |s| &mut s.cpu),
        ("Gráfica", |s| &mut s.gpu),
        ("Memoria", |s| &mut s.mem),
        ("Red", |s| &mut s.net),
        ("Discos", |s| &mut s.disk),
        ("Temperaturas", |s| &mut s.temps),
        ("Programas que más consumen", |s| &mut s.procs),
    ];
    egui::Grid::new("show").spacing(vec2(26.0, 9.0)).show(ui, |ui| {
        ui.label("");
        for (name, ..) in columns.iter() {
            ui.label(RichText::new(*name).color(MUTED));
        }
        ui.end_row();
        for (i, (name, field)) in rows.into_iter().enumerate() {
            ui.label(name);
            for (_, show, programs) in columns.iter_mut() {
                if i < 6 || *programs {
                    ui.checkbox(field(show), "");
                } else {
                    ui.label("");
                }
            }
            ui.end_row();
        }
    });
}

fn settings(ui: &mut Ui, shared: &Shared, st: &mut PanelState) {
    let mut s = shared.settings.lock().unwrap().clone();
    let group = |ui: &mut Ui, name: &str, add: &mut dyn FnMut(&mut Ui)| {
        egui::Frame::new().fill(CARD).corner_radius(14).inner_margin(18).show(ui, |ui| {
            ui.set_width(560.0_f32.min(ui.available_width()));
            ui.spacing_mut().item_spacing.y = 10.0;
            ui.label(RichText::new(name).font(bold(15.0)));
            add(ui);
        });
        ui.add_space(10.0);
    };
    group(ui, "Qué monitorear", &mut |ui| {
        let mut columns: Vec<(&str, &mut Show, bool)> = Vec::new();
        if cfg!(windows) {
            columns.push(("Barra", &mut s.strip_show, false));
        }
        columns.push(("Widget", &mut s.widget_show, false));
        columns.push(("Panel", &mut s.panel_show, true));
        what_to_show(ui, &mut columns);
        if cfg!(windows) && shared.snap.lock().unwrap().cpu_temp.is_none() {
            let text = "Falta la temperatura del procesador: Windows no la entrega por sí solo. Abre Core Temp \
                        y aparecerá aquí en unos segundos. También sirve AIDA64 con la memoria compartida activada.";
            ui.add(egui::Label::new(RichText::new(text).color(MUTED)).wrap());
        }
    });
    group(ui, "Widget flotante", &mut |ui| {
        ui.checkbox(&mut s.widget, "Mostrar el widget en el escritorio");
        ui.add_enabled_ui(s.widget, |ui| {
            ui.checkbox(&mut s.widget_on_top, "Mantener sobre las demás ventanas");
            ui.checkbox(&mut s.widget_locked, "Fijar en su lugar");
            ui.horizontal(|ui| {
                ui.label("Opacidad del fondo");
                let f = |v: f64, _: std::ops::RangeInclusive<usize>| format!("{:.0}%", v * 100.0);
                ui.add(egui::Slider::new(&mut s.widget_opacity, 0.2..=1.0).custom_formatter(f));
            });
        });
    });
    #[cfg(windows)]
    group(ui, "Barra de tareas", &mut |ui| {
        ui.checkbox(&mut s.strip, "Mostrar los medidores en la barra de tareas");
        ui.add_enabled_ui(s.strip, |ui| {
            let screens = platform::taskbar_count();
            if screens > 1 {
                ui.horizontal(|ui| {
                    ui.label("Pantalla");
                    ui.radio_value(&mut s.strip_screen, 0, "Principal");
                    for i in 1..screens {
                        ui.radio_value(&mut s.strip_screen, i, format!("Pantalla {}", i + 1));
                    }
                });
            }
            ui.horizontal(|ui| {
                ui.label("Ubicación");
                ui.radio_value(&mut s.strip_side, StripSide::Left, "A la izquierda");
                ui.radio_value(&mut s.strip_side, StripSide::Right, "Lo más cerca del reloj");
            });
        });
        ui.label(RichText::new("Usan un espacio libre de la barra. Si no queda ninguno, se ocultan.").color(MUTED));
    });
    #[cfg(target_os = "macos")]
    group(ui, "Barra de menús", &mut |ui| {
        ui.checkbox(&mut s.strip, "Mostrar CPU, GPU y RAM junto al icono");
    });
    group(ui, "General", &mut |ui| {
        if ui
            .checkbox(
                &mut st.autostart,
                if cfg!(windows) { "Abrir Pulso al iniciar Windows" } else { "Abrir Pulso al iniciar sesión" },
            )
            .changed()
        {
            platform::set_autostart(st.autostart);
            st.autostart = platform::autostart();
        }
        #[cfg(windows)]
        ui.checkbox(&mut s.hide_in_fullscreen, "Ocultar widget y medidores con juegos o videos a pantalla completa");
        #[cfg(windows)]
        ui.checkbox(
            &mut s.auto_update,
            format!("Actualizar Pulso automáticamente (versión actual: {})", env!("CARGO_PKG_VERSION")),
        );
        ui.checkbox(&mut s.ping, "Medir la latencia de Internet (un ping a 1.1.1.1 cada 5 segundos)");
    });
    ui.add(egui::Label::new(
        RichText::new(if cfg!(windows) {
            "Cerrar esta ventana no cierra Pulso: sigue en la bandeja, junto al reloj. Para salir, haz clic derecho en su icono."
        } else {
            "Cerrar esta ventana no cierra Pulso: sigue en la barra de menús, arriba. Para salir, haz clic derecho en su icono."
        })
            .color(MUTED),
    ).wrap());
    shared.edit(|current| {
        // The widget may have moved meanwhile; keep its live position.
        s.widget_pos = current.widget_pos;
        *current = s;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grid_fits_every_width() {
        let natural = [210.0, 210.0, 210.0, 185.0, 185.0, 185.0, 250.0, 280.0, 235.0];
        for (w, cols) in [(1880.0, 3), (1200.0, 3), (900.0, 2), (400.0, 1)] {
            let (r, h) = grid(pos2(0.0, 0.0), vec2(w, 500.0), &natural);
            assert_eq!(r.iter().filter(|c| c.top() == 0.0).count(), cols);
            for (i, a) in r.iter().enumerate() {
                assert!(a.height() >= natural[i] && a.right() <= w + 0.1 && a.bottom() <= h + 0.1);
                assert!(r[i + 1..].iter().all(|b| !a.shrink(1.0).intersects(*b)));
            }
        }
        // A tall window is filled exactly.
        assert!((grid(pos2(0.0, 0.0), vec2(1200.0, 1400.0), &natural).1 - 1400.0).abs() < 0.1);
    }
}
