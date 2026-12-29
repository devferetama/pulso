//! The floating widget and the taskbar strip.
use crate::charts::{self, area};
use crate::model::*;
use crate::theme::*;
use eframe::egui::{self, Align2, Color32, CursorIcon, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};
use std::sync::atomic::Ordering;

pub const WIDGET_SIZE: egui::Vec2 = vec2(272.0, 214.0);
#[cfg_attr(not(windows), allow(dead_code))]
pub const STRIP_WIDTH: f32 = 300.0;
/// With the temperatures column.
#[cfg_attr(not(windows), allow(dead_code))]
pub const STRIP_WIDTH_TEMPS: f32 = 344.0;

pub fn mem_pct(s: &Snapshot) -> f32 {
    if s.mem_total == 0 { 0.0 } else { s.mem_used as f32 / s.mem_total as f32 * 100.0 }
}

pub fn temp_color(t: f32) -> Color32 {
    if t >= 95.0 {
        BAD
    } else if t >= 85.0 {
        WARN
    } else {
        MUTED
    }
}

/// The two temperatures that fit on the taskbar, with their colour: name, value, colour.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn strip_temps(s: &Snapshot) -> Vec<(&'static str, f32, Color32)> {
    let gpu = s.gpu.as_ref().and_then(|g| g.temp).map(|t| ("GPU", t, temp_color(t)));
    // Disks run cooler than chips, so they are judged earlier, as in the panel.
    let disk = s.disks.iter().filter_map(|d| d.temp).reduce(f32::max);
    let disk = disk.map(|t| ("Disco", t, if t >= 70.0 { WARN } else { MUTED }));
    gpu.into_iter().chain(disk).collect()
}

/// The meters next to the menu bar icon. Kept short: macOS hides items that do not fit.
#[cfg(target_os = "macos")]
pub fn menu_bar_text(s: &Snapshot, temps: bool) -> String {
    let temp = |t: Option<f32>| t.filter(|_| temps).map(|t| format!(" {t:.0}°")).unwrap_or_default();
    let gpu = s.gpu.as_ref().map(|g| format!("  GPU {}{}", pct(g.load), temp(g.temp))).unwrap_or_default();
    format!("CPU {}{}{gpu}  RAM {}", pct(s.cpu), temp(s.cpu_temp), pct(mem_pct(s)))
}

pub fn widget(ui: &mut Ui, shared: &Shared) {
    let settings = shared.settings.lock().unwrap().clone();
    let snap = shared.snap.lock().unwrap().clone();
    let (down, up) = {
        let h = shared.history.lock().unwrap();
        (h.last(Series::Down, 60), h.last(Series::Up, 60))
    };
    let rect = Rect::from_min_size(Pos2::ZERO, WIDGET_SIZE).shrink(1.0);
    let resp = ui.interact(rect, ui.scope_id().with("body"), Sense::click_and_drag());
    let p = ui.painter().clone();
    p.rect(
        rect,
        18.0,
        CARD.gamma_multiply(settings.widget_opacity),
        Stroke::new(1.0, Color32::from_white_alpha(26)),
        egui::StrokeKind::Inside,
    );

    // Three gauges.
    let gpu = snap.gpu.as_ref();
    let mem_note = bytes(snap.mem_used as f64);
    // Temperature where the system gives it (macOS), clock speed otherwise.
    let cpu_note = match snap.cpu_temp {
        Some(t) => format!("{t:.0} °C"),
        None if snap.cpu_ghz > 0.0 => format!("{} GHz", num(snap.cpu_ghz as f64, 1)),
        None => "–".into(),
    };
    let gauges = [
        ("CPU", Some(snap.cpu), CPU, cpu_note, snap.cpu_temp.map_or(MUTED, temp_color)),
        (
            "GPU",
            gpu.map(|g| g.load),
            GPU,
            gpu.and_then(|g| g.temp).map_or("–".into(), |t| format!("{t:.0} °C")),
            gpu.and_then(|g| g.temp).map_or(MUTED, temp_color),
        ),
        ("RAM", Some(mem_pct(&snap)), MEM, mem_note, MUTED),
    ];
    for (i, (name, value, color, note, note_color)) in gauges.into_iter().enumerate() {
        let c = pos2(rect.left() + rect.width() * (i as f32 * 2.0 + 1.0) / 6.0, rect.top() + 48.0);
        // Not animated on purpose: the widget is always visible and must cost one repaint per second.
        charts::ring(&p, c, 29.0, 6.0, value.unwrap_or(0.0) / 100.0, color);
        let label = value.map_or("–".into(), |v| format!("{v:.0}"));
        p.text(c - vec2(0.0, 1.0), Align2::CENTER_CENTER, label, bold(20.0), INK);
        p.text(c + vec2(0.0, 44.0), Align2::CENTER_CENTER, name, bold(12.0), INK);
        p.text(c + vec2(0.0, 59.0), Align2::CENTER_CENTER, note, font(11.5), note_color);
    }

    // Network sparkline, down and up on one shared scale.
    let plot = Rect::from_min_max(rect.left_top() + vec2(16.0, 124.0), rect.right_bottom() - vec2(16.0, 34.0));
    let max = charts::nice_max(down.iter().chain(&up).copied().fold(0.0, f32::max));
    p.hline(plot.x_range(), plot.bottom(), Stroke::new(1.0, LINE));
    for (data, color) in [(&down, DOWN), (&up, UP)] {
        let pts: Vec<Pos2> = data
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let age = (data.len() - 1 - i) as f32;
                pos2(plot.right() - age * plot.width() / 59.0, plot.bottom() - v / max * plot.height())
            })
            .collect();
        if pts.len() > 1 {
            area(&p, &pts, plot.top(), plot.bottom(), color, 0.3);
            p.line(pts, Stroke::new(1.5, color));
        }
    }
    let y = rect.bottom() - 18.0;
    let arrows = [("Bajada", snap.down_bps, DOWN, plot.left()), ("Subida", snap.up_bps, UP, plot.center().x + 4.0)];
    for (name, v, color, x) in arrows {
        p.circle_filled(pos2(x + 4.0, y), 4.0, color);
        let g = p.text(pos2(x + 13.0, y), Align2::LEFT_CENTER, name, font(11.5), MUTED);
        p.text(pos2(g.right() + 5.0, y), Align2::LEFT_CENTER, rate(v as f32), font(11.5), INK);
    }

    if !settings.widget_locked && resp.drag_started_by(egui::PointerButton::Primary) {
        // egui only drags focused windows, and on Windows the widget never takes the focus.
        #[cfg(windows)]
        crate::platform::drag_overlay(crate::WIDGET_TITLE);
        #[cfg(not(windows))]
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    if resp.double_clicked() {
        shared.open_panel();
        ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
    }
    if resp.secondary_clicked() {
        crate::MENU_REQUEST.store(true, Ordering::Relaxed);
        ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
    }
    resp.on_hover_cursor(if settings.widget_locked { CursorIcon::Default } else { CursorIcon::Grab });

    // Remember where the user left it.
    if let Some(r) = ui.input(|i| i.viewport().outer_rect)
        && settings.widget_pos != Some([r.min.x, r.min.y])
        && !ui.input(|i| i.pointer.any_down())
    {
        shared.edit(|s| s.widget_pos = Some([r.min.x, r.min.y]));
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn strip(ui: &mut Ui, shared: &Shared, light: bool, temps: bool) {
    let snap = shared.snap.lock().unwrap().clone();
    let rect = ui.ctx().viewport_rect();
    let resp = ui.interact(rect, ui.scope_id().with("strip"), Sense::click());
    let p = ui.painter().clone();
    let (ink, muted) =
        if light { (Color32::from_gray(20), Color32::from_gray(80)) } else { (INK, Color32::from_gray(190)) };
    // An almost invisible fill keeps the transparent area clickable.
    let hover = if resp.hovered() { 22 } else { 2 };
    let fill = if light { Color32::from_black_alpha(hover) } else { Color32::from_white_alpha(hover) };
    p.rect_filled(rect.shrink2(vec2(0.0, 4.0)), 6.0, fill);

    let (y1, y2) = (rect.center().y - 8.5, rect.center().y + 8.0);
    let gpu = snap.gpu.as_ref();
    let cols = [
        ("CPU", Some(snap.cpu), CPU, None, 8.0),
        ("GPU", gpu.map(|g| g.load), GPU, gpu.and_then(|g| g.temp).filter(|_| !temps), 68.0),
        ("RAM", Some(mem_pct(&snap)), MEM, None, if temps { 128.0 } else { 150.0 }),
    ];
    for (name, value, color, temp, x) in cols {
        // A small vertical level next to each value.
        let bar = Rect::from_min_max(pos2(x, y1 - 6.0), pos2(x + 4.0, y2 + 6.0));
        p.rect_filled(bar, 2.0, color.gamma_multiply(0.28));
        let h = bar.height() * value.unwrap_or(0.0).clamp(0.0, 100.0) / 100.0;
        p.rect_filled(Rect::from_min_max(pos2(bar.left(), bar.bottom() - h), bar.max), 2.0, color);
        p.text(pos2(x + 10.0, y1), Align2::LEFT_CENTER, name, font(11.0), muted);
        let r = p.text(pos2(x + 10.0, y2), Align2::LEFT_CENTER, value.map_or("–".into(), pct), bold(13.0), ink);
        if let Some(t) = temp {
            let c = if t >= 85.0 && !light { temp_color(t) } else { muted };
            p.text(pos2(r.right() + 5.0, y2), Align2::LEFT_CENTER, format!("{t:.0}°"), font(12.0), c);
        }
    }
    let mut net_x = 216.0;
    if temps {
        net_x += STRIP_WIDTH_TEMPS - STRIP_WIDTH;
        for ((name, t, color), y) in strip_temps(&snap).into_iter().zip([y1, y2]) {
            p.text(pos2(188.0, y), Align2::LEFT_CENTER, name, font(11.0), muted);
            let c = if color != MUTED && !light { color } else { ink };
            p.text(pos2(246.0, y), Align2::RIGHT_CENTER, format!("{t:.0}°"), bold(12.0), c);
        }
    }
    for (y, v, up) in [(y1, snap.down_bps, false), (y2, snap.up_bps, true)] {
        let c = pos2(net_x, y);
        let d = if up { -1.0 } else { 1.0 };
        let tri = vec![c + vec2(-4.0, -3.0 * d), c + vec2(4.0, -3.0 * d), c + vec2(0.0, 3.5 * d)];
        p.add(egui::Shape::convex_polygon(tri, if up { UP } else { DOWN }, Stroke::NONE));
        p.text(pos2(net_x + 10.0, y), Align2::LEFT_CENTER, rate(v as f32), font(12.0), ink);
    }

    if resp.clicked() {
        shared.open_panel();
        ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
    }
    if resp.secondary_clicked() {
        crate::MENU_REQUEST.store(true, Ordering::Relaxed);
        ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::model::Gpu;

    #[test]
    fn menu_bar_shows_temperatures_only_when_known_and_wanted() {
        let gpu = Gpu { load: 8.0, temp: None, ..Default::default() };
        let s = Snapshot { cpu: 12.0, cpu_temp: Some(54.6), gpu: Some(gpu), ..Default::default() };
        let (cpu, gpu, ram) = (pct(12.0), pct(8.0), pct(0.0));
        assert_eq!(menu_bar_text(&s, true), format!("CPU {cpu} 55°  GPU {gpu}  RAM {ram}"));
        assert_eq!(menu_bar_text(&s, false), format!("CPU {cpu}  GPU {gpu}  RAM {ram}"));
    }
}
