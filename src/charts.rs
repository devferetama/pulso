//! Time charts, rings and meters painted by hand.
use crate::theme::*;
use eframe::egui::{self, Align2, Color32, Mesh, Painter, Pos2, Rect, Sense, Shape, Stroke, Ui, pos2, vec2};

pub struct Line<'a> {
    pub name: &'a str,
    pub color: Color32,
    pub data: Vec<f32>,
}

pub struct Chart<'a> {
    pub id: &'a str,
    pub lines: Vec<Line<'a>>,
    /// Samples (seconds) across the full width.
    pub window: usize,
    /// Fixed top of the scale, or None to fit the data (byte rates).
    pub max: Option<f32>,
    pub format: fn(f32) -> String,
    /// 0..=1, how far the newest sample has scrolled in.
    pub phase: f32,
    /// Total samples ever recorded, to align buckets.
    pub pushed: usize,
}

/// Next 1/2/5 step in binary units.
pub fn nice_max(v: f32) -> f32 {
    let mut unit = 1024.0_f32;
    loop {
        for m in [1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0] {
            if v <= m * unit && m * unit >= 100.0 * 1024.0 {
                return m * unit;
            }
        }
        unit *= 1024.0;
        if !unit.is_finite() || unit > 1e18 {
            return v.max(1.0);
        }
    }
}

/// Max per bucket: (age in samples of the bucket's newest sample, value).
/// Buckets are aligned to absolute sample numbers so peaks do not flicker as time advances.
pub fn buckets(data: &[f32], pushed: usize, size: usize) -> Vec<(f32, f32)> {
    let first = pushed.saturating_sub(data.len());
    let mut out: Vec<(f32, f32)> = Vec::new();
    let mut current = usize::MAX;
    for (i, &v) in data.iter().enumerate() {
        let age = (data.len() - 1 - i) as f32;
        let b = (first + i) / size;
        if b == current
            && let Some(last) = out.last_mut()
        {
            last.0 = age;
            last.1 = last.1.max(v); // f32::max ignores NaN
        } else {
            out.push((age, v));
            current = b;
        }
    }
    out
}

/// Monotone cubic through the points, so peaks are never overshot.
fn smooth(p: &[Pos2]) -> Vec<Pos2> {
    if p.len() < 3 {
        return p.to_vec();
    }
    let slope = |i: usize| (p[i + 1].y - p[i].y) / (p[i + 1].x - p[i].x);
    let tangent = |i: usize| {
        if i == 0 || i == p.len() - 1 {
            return 0.0;
        }
        let (a, b) = (slope(i - 1), slope(i));
        if a * b <= 0.0 { 0.0 } else { 2.0 * a * b / (a + b) }
    };
    const STEPS: usize = 5;
    let mut out = Vec::with_capacity(p.len() * STEPS);
    for i in 0..p.len() - 1 {
        let (h, m0, m1) = (p[i + 1].x - p[i].x, tangent(i), tangent(i + 1));
        for s in 0..STEPS {
            let t = s as f32 / STEPS as f32;
            let (t2, t3) = (t * t, t * t * t);
            let y = (2.0 * t3 - 3.0 * t2 + 1.0) * p[i].y
                + (t3 - 2.0 * t2 + t) * h * m0
                + (3.0 * t2 - 2.0 * t3) * p[i + 1].y
                + (t3 - t2) * h * m1;
            out.push(pos2(p[i].x + h * t, y));
        }
    }
    out.push(p[p.len() - 1]);
    out
}

pub fn area(painter: &Painter, points: &[Pos2], top: f32, base: f32, color: Color32, strength: f32) {
    let mut mesh = Mesh::default();
    for p in points {
        let t = ((base - p.y) / (base - top).max(1.0)).clamp(0.0, 1.0);
        mesh.colored_vertex(*p, color.gamma_multiply(strength * (0.25 + 0.75 * t)));
        mesh.colored_vertex(pos2(p.x, base), color.gamma_multiply(0.0));
    }
    for i in 0..points.len().saturating_sub(1) as u32 {
        mesh.add_triangle(i * 2, i * 2 + 1, i * 2 + 2);
        mesh.add_triangle(i * 2 + 1, i * 2 + 3, i * 2 + 2);
    }
    painter.add(Shape::mesh(mesh));
}

pub fn chart(ui: &mut Ui, rect: Rect, c: Chart) {
    let painter = ui.painter().with_clip_rect(rect.expand2(vec2(0.0, 1.0)));
    let peak = c.lines.iter().flat_map(|l| &l.data).copied().fold(0.0, f32::max);
    let max = c
        .max
        .unwrap_or_else(|| ui.ctx().animate_value_with_time(ui.scope_id().with((c.id, "max")), nice_max(peak), 0.25));
    for i in 0..=2 {
        let y = rect.bottom() - rect.height() * i as f32 / 2.0;
        painter.hline(rect.x_range(), y, Stroke::new(1.0, if i == 0 { LINE } else { LINE.gamma_multiply(0.6) }));
    }

    let dx = rect.width() / (c.window - 1).max(1) as f32;
    let size = (c.window as f32 / (rect.width() / 2.0)).ceil().max(1.0) as usize;
    let x_of = |age: f32| rect.right() + (1.0 - c.phase - age) * dx;
    let y_of = |v: f32| rect.bottom() - (v / max).clamp(0.0, 1.0) * rect.height();

    for line in &c.lines {
        let pts = buckets(&line.data, c.pushed, size);
        // NaN splits the line into separate runs.
        for run in pts.split(|p| p.1.is_nan()) {
            let raw: Vec<Pos2> = run.iter().map(|&(age, v)| pos2(x_of(age), y_of(v))).collect();
            let pts = if dx > 2.5 { smooth(&raw) } else { raw };
            if pts.len() > 1 {
                let strength = if c.lines.len() > 1 { 0.22 } else { 0.38 };
                area(&painter, &pts, rect.top(), rect.bottom(), line.color, strength);
                painter.line(pts, Stroke::new(2.0, line.color));
            }
        }
    }
    painter.text(rect.left_top() + vec2(0.0, 3.0), Align2::LEFT_TOP, (c.format)(max), font(10.5), MUTED);

    let resp = ui.interact(rect, ui.scope_id().with(c.id), Sense::hover());
    let Some(p) = resp.hover_pos() else { return };
    let len = c.lines.iter().map(|l| l.data.len()).max().unwrap_or(0);
    let age = ((rect.right() - p.x) / dx).round().max(0.0) as usize;
    if age >= len {
        return;
    }
    let x = x_of(age as f32).min(rect.right() - 0.5);
    painter.vline(x, rect.y_range(), Stroke::new(1.0, MUTED));
    for l in &c.lines {
        if let Some(&v) = l.data.len().checked_sub(age + 1).and_then(|i| l.data.get(i))
            && !v.is_nan()
        {
            painter.circle(pos2(x, y_of(v)), 4.0, l.color, Stroke::new(2.0, CARD));
        }
    }
    resp.on_hover_ui_at_pointer(|ui| {
        let when = if age == 0 {
            "ahora".to_owned()
        } else if age < 60 {
            format!("hace {age} s")
        } else {
            format!("hace {} min {} s", age / 60, age % 60)
        };
        ui.label(egui::RichText::new(when).color(MUTED).size(12.0));
        for l in &c.lines {
            let v = l.data.len().checked_sub(age + 1).map_or(f32::NAN, |i| l.data[i]);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 4.0, l.color);
                ui.label(format!("{}  {}", l.name, if v.is_nan() { "sin dato".into() } else { (c.format)(v) }));
            });
        }
    });
}

/// Circular gauge with its value in the middle. `value` is 0..=1.
pub fn ring(painter: &Painter, center: Pos2, radius: f32, width: f32, value: f32, color: Color32) {
    painter.circle_stroke(center, radius, Stroke::new(width, color.gamma_multiply(0.2)));
    let value = value.clamp(0.0, 1.0);
    if value < 0.004 {
        return;
    }
    let steps = (value * 72.0).ceil() as usize + 1;
    let at = |i: usize| {
        let a = (i as f32 / steps as f32 * value - 0.25) * std::f32::consts::TAU;
        center + radius * vec2(a.cos(), a.sin())
    };
    let pts: Vec<Pos2> = (0..=steps).map(at).collect();
    painter.circle_filled(pts[0], width / 2.0, color);
    painter.circle_filled(pts[steps], width / 2.0, color);
    painter.line(pts, Stroke::new(width, color));
}

/// Horizontal meter on a tinted track.
pub fn meter(painter: &Painter, rect: Rect, value: f32, color: Color32) {
    let r = rect.height() / 2.0;
    painter.rect_filled(rect, r, color.gamma_multiply(0.2));
    let w = rect.width() * value.clamp(0.0, 1.0);
    if w > 0.5 {
        painter.rect_filled(Rect::from_min_size(rect.min, vec2(w.max(rect.height()), rect.height())), r, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scale_steps() {
        assert_eq!(nice_max(0.0), 100.0 * 1024.0);
        assert_eq!(nice_max(150.0 * 1024.0), 200.0 * 1024.0);
        assert_eq!(nice_max(3.0 * 1048576.0), 5.0 * 1048576.0);
    }
    #[test]
    fn buckets_keep_peaks_and_alignment() {
        // Samples 1..=6 were pushed; bucket size 4 splits them as [1,2,3] [4,5,6] (indices 0..4, 4..8).
        let b = buckets(&[1.0, 9.0, 3.0, 4.0, 5.0, 6.0], 6, 4);
        assert_eq!(b, vec![(2.0, 9.0), (0.0, 6.0)]);
        // One more sample leaves the finished bucket's value untouched.
        assert_eq!(buckets(&[1.0, 9.0, 3.0, 4.0, 5.0, 6.0, 0.0], 7, 4)[0].1, 9.0);
    }
}
