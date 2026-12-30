//! The floating widget and the taskbar strip.
use crate::charts::{self, area};
use crate::model::*;
use crate::theme::*;
use eframe::egui::{self, Align2, Color32, CursorIcon, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};
use std::sync::atomic::Ordering;

/// The widget with everything in it; its real size depends on what is shown.
pub const WIDGET_SIZE: egui::Vec2 = vec2(272.0, 214.0);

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

/// The disk that is working the most, in percent.
fn disk_load(s: &Snapshot) -> Option<f32> {
    s.disks.iter().map(|d| d.active).filter(|v| v.is_finite()).reduce(f32::max)
}

fn disk_temp(s: &Snapshot) -> Option<f32> {
    s.disks.iter().filter_map(|d| d.temp).reduce(f32::max)
}

/// Disks run cooler than chips, so they are judged earlier, as in the panel.
fn disk_color(t: f32) -> Color32 {
    if t >= 70.0 { WARN } else { MUTED }
}

/// Zero when there is nothing to show.
pub fn widget_size(show: &Show) -> egui::Vec2 {
    let rings = [show.cpu, show.gpu, show.mem, show.disk].iter().filter(|on| **on).count();
    if rings == 0 && !show.net {
        return egui::Vec2::ZERO;
    }
    let width = if show.net { WIDGET_SIZE.x } else { 0.0 };
    let net_top = if rings > 0 { 124.0 } else { 16.0 };
    vec2(width.max(rings as f32 * 90.0 + 2.0), if show.net { net_top + 90.0 } else { 128.0 })
}

/// Temperatures known now of the things that are shown: name, value and colour.
#[cfg(windows)]
fn strip_temps(s: &Snapshot, show: &Show) -> Vec<(&'static str, f32, Color32)> {
    if !show.temps {
        return Vec::new();
    }
    let cpu = s.cpu_temp.filter(|_| show.cpu).map(|t| ("CPU", t, temp_color(t)));
    let gpu = s.gpu.as_ref().and_then(|g| g.temp).filter(|_| show.gpu).map(|t| ("GPU", t, temp_color(t)));
    let disk = disk_temp(s).filter(|_| show.disk).map(|t| ("Disco", t, disk_color(t)));
    [cpu, gpu, disk].into_iter().flatten().collect()
}

#[cfg(windows)]
const GAUGE: f32 = 60.0;
/// Two temperatures, one above the other.
#[cfg(windows)]
const TEMPS: f32 = 72.0;

/// Zero when there is nothing to show.
#[cfg(windows)]
pub fn strip_width(s: &Snapshot, show: &Show) -> f32 {
    let gauges = [show.cpu, show.gpu, show.mem, show.disk].iter().filter(|on| **on).count();
    let temps = strip_temps(s, show).len().div_ceil(2);
    let width = gauges as f32 * GAUGE + temps as f32 * TEMPS + if show.net { 84.0 } else { 0.0 };
    if width > 0.0 { width + 8.0 } else { 0.0 }
}

/// Shorter and shorter forms of the strip, for a taskbar without room.
#[cfg(windows)]
pub fn strip_forms(show: &Show) -> [Show; 3] {
    [*show, Show { temps: false, ..*show }, Show { temps: false, disk: false, ..*show }]
}

pub fn widget(ui: &mut Ui, shared: &Shared) {
    let settings = shared.settings.lock().unwrap().clone();
    let show = settings.widget_show;
    let snap = shared.snap.lock().unwrap().clone();
    let (down, up) = {
        let h = shared.history.lock().unwrap();
        (h.last(Series::Down, 60), h.last(Series::Up, 60))
    };
    let rect = Rect::from_min_size(Pos2::ZERO, widget_size(&show)).shrink(1.0);
    let resp = ui.interact(rect, ui.scope_id().with("body"), Sense::click_and_drag());
    let p = ui.painter().clone();
    p.rect(
        rect,
        18.0,
        CARD.gamma_multiply(settings.widget_opacity),
        Stroke::new(1.0, Color32::from_white_alpha(26)),
        egui::StrokeKind::Inside,
    );

    // Up to four gauges, each with its temperature below if it is known.
    let gpu = snap.gpu.as_ref();
    let note = |t: Option<f32>, color: fn(f32) -> Color32, other: String| match t.filter(|_| show.temps) {
        Some(t) => (format!("{t:.0} °C"), color(t)),
        None => (other, MUTED),
    };
    let ghz = if snap.cpu_ghz > 0.0 { format!("{} GHz", num(snap.cpu_ghz as f64, 1)) } else { "–".into() };
    let vram = gpu.map_or("–".into(), |g| bytes(g.mem_used as f64));
    let gauges = [
        (show.cpu, "CPU", Some(snap.cpu), CPU, note(snap.cpu_temp, temp_color, ghz)),
        (show.gpu, "GPU", gpu.map(|g| g.load), GPU, note(gpu.and_then(|g| g.temp), temp_color, vram)),
        (show.mem, "RAM", Some(mem_pct(&snap)), MEM, (bytes(snap.mem_used as f64), MUTED)),
        (show.disk, "Disco", disk_load(&snap), READ, note(disk_temp(&snap), disk_color, String::new())),
    ];
    let gauges: Vec<_> = gauges.into_iter().filter(|g| g.0).collect();
    let count = gauges.len() as f32;
    for (i, (_, name, value, color, (note, note_color))) in gauges.into_iter().enumerate() {
        let c = pos2(rect.left() + rect.width() * (i as f32 * 2.0 + 1.0) / (count * 2.0), rect.top() + 48.0);
        // Not animated on purpose: the widget is always visible and must cost one repaint per second.
        charts::ring(&p, c, 29.0, 6.0, value.unwrap_or(0.0) / 100.0, color);
        let label = value.map_or("–".into(), |v| format!("{v:.0}"));
        p.text(c - vec2(0.0, 1.0), Align2::CENTER_CENTER, label, bold(20.0), INK);
        p.text(c + vec2(0.0, 44.0), Align2::CENTER_CENTER, name, bold(12.0), INK);
        p.text(c + vec2(0.0, 59.0), Align2::CENTER_CENTER, note, font(11.5), note_color);
    }

    if show.net {
        network(&p, rect, if count > 0.0 { 124.0 } else { 16.0 }, &snap, &down, &up);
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

/// Network sparkline, down and up on one shared scale.
fn network(p: &egui::Painter, rect: Rect, top: f32, snap: &Snapshot, down: &[f32], up: &[f32]) {
    let plot = Rect::from_min_max(rect.left_top() + vec2(16.0, top), rect.right_bottom() - vec2(16.0, 34.0));
    let max = charts::nice_max(down.iter().chain(up).copied().fold(0.0, f32::max));
    p.hline(plot.x_range(), plot.bottom(), Stroke::new(1.0, LINE));
    for (data, color) in [(down, DOWN), (up, UP)] {
        let pts: Vec<Pos2> = data
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let age = (data.len() - 1 - i) as f32;
                pos2(plot.right() - age * plot.width() / 59.0, plot.bottom() - v / max * plot.height())
            })
            .collect();
        if pts.len() > 1 {
            area(p, &pts, plot.top(), plot.bottom(), color, 0.3);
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
}

#[cfg(windows)]
pub fn strip(ui: &mut Ui, shared: &Shared, light: bool, show: &Show) {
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
        (show.cpu, "CPU", Some(snap.cpu), CPU),
        (show.gpu, "GPU", gpu.map(|g| g.load), GPU),
        (show.mem, "RAM", Some(mem_pct(&snap)), MEM),
        (show.disk, "Disco", disk_load(&snap), READ),
    ];
    let mut x = 8.0;
    for (_, name, value, color) in cols.into_iter().filter(|c| c.0) {
        // A small vertical level next to each value.
        let bar = Rect::from_min_max(pos2(x, y1 - 6.0), pos2(x + 4.0, y2 + 6.0));
        p.rect_filled(bar, 2.0, color.gamma_multiply(0.28));
        let h = bar.height() * value.unwrap_or(0.0).clamp(0.0, 100.0) / 100.0;
        p.rect_filled(Rect::from_min_max(pos2(bar.left(), bar.bottom() - h), bar.max), 2.0, color);
        p.text(pos2(x + 10.0, y1), Align2::LEFT_CENTER, name, font(11.0), muted);
        p.text(pos2(x + 10.0, y2), Align2::LEFT_CENTER, value.map_or("–".into(), pct), bold(13.0), ink);
        x += GAUGE;
    }
    for pair in strip_temps(&snap, show).chunks(2) {
        // One alone goes in the middle.
        let rows = if pair.len() == 1 { [(y1 + y2) / 2.0; 2] } else { [y1, y2] };
        for (&(name, t, color), y) in pair.iter().zip(rows) {
            p.text(pos2(x, y), Align2::LEFT_CENTER, name, font(11.0), muted);
            let c = if color != MUTED && !light { color } else { ink };
            p.text(pos2(x + 58.0, y), Align2::RIGHT_CENTER, format!("{t:.0}°"), bold(12.0), c);
        }
        x += TEMPS;
    }
    for (y, v, up) in [(y1, snap.down_bps, false), (y2, snap.up_bps, true)].into_iter().filter(|_| show.net) {
        let c = pos2(x, y);
        let d = if up { -1.0 } else { 1.0 };
        let tri = vec![c + vec2(-4.0, -3.0 * d), c + vec2(4.0, -3.0 * d), c + vec2(0.0, 3.5 * d)];
        p.add(egui::Shape::convex_polygon(tri, if up { UP } else { DOWN }, Stroke::NONE));
        p.text(pos2(x + 10.0, y), Align2::LEFT_CENTER, rate(v as f32), font(12.0), ink);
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

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn sizes_follow_what_is_shown() {
        let none = Show { cpu: false, gpu: false, mem: false, net: false, disk: false, temps: false, procs: true };
        let mut s = Snapshot { cpu_temp: Some(50.0), ..Default::default() };
        let usual = Show { disk: false, ..Default::default() };
        assert_eq!(widget_size(&usual), WIDGET_SIZE);
        assert_eq!((widget_size(&none), strip_width(&s, &none)), (egui::Vec2::ZERO, 0.0));
        assert_eq!(strip_width(&s, &Show { cpu: true, ..none }), 68.0);
        assert_eq!(strip_width(&s, &Show { gpu: true, temps: true, ..none }), 68.0);
        assert_eq!(strip_width(&s, &usual), 344.0);
        s.disks = vec![Disk { temp: Some(40.0), ..Default::default() }];
        assert_eq!(strip_width(&s, &usual), 344.0);
        s.gpu = Some(Gpu { temp: Some(60.0), ..Default::default() });
        assert_eq!(strip_width(&s, &usual), 344.0);
        assert_eq!(strip_width(&s, &Show::default()), 476.0);
        let widths = strip_forms(&usual).map(|f| strip_width(&s, &f));
        assert!(widths[0] > widths[1] && widths[1] >= widths[2]);
    }
}
