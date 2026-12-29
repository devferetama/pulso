//! The app icon, drawn in code so the window, the tray and the .exe share it.

/// The pulse line, in a unit square.
pub const PULSE: [(f32, f32); 7] =
    [(0.14, 0.54), (0.32, 0.54), (0.42, 0.26), (0.55, 0.78), (0.65, 0.44), (0.71, 0.54), (0.86, 0.54)];

/// RGBA pixels, top row first.
pub fn rgba(size: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    let px = 1.0 / size as f32;
    let half_width = 0.045_f32.max(px * 0.8);
    for y in 0..size {
        for x in 0..size {
            let (u, v) = ((x as f32 + 0.5) * px, (y as f32 + 0.5) * px);
            // Rounded square.
            let r = 0.24;
            let (qx, qy) = ((u - 0.5).abs() - 0.5 + r, (v - 0.5).abs() - 0.5 + r);
            let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
            let alpha = (0.5 - d / px).clamp(0.0, 1.0);
            // Distance to the pulse line.
            let line = PULSE
                .windows(2)
                .map(|w| {
                    let ((ax, ay), (bx, by)) = (w[0], w[1]);
                    let (dx, dy) = (bx - ax, by - ay);
                    let t = (((u - ax) * dx + (v - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
                    (u - ax - dx * t).hypot(v - ay - dy * t)
                })
                .fold(f32::MAX, f32::min);
            let on = (0.5 - (line - half_width) / px).clamp(0.0, 1.0);
            let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
            let bg = [mix(38.0, 18.0, v), mix(48.0, 22.0, v), mix(68.0, 32.0, v)];
            let fg = [mix(74.0, 20.0, u), mix(160.0, 214.0, u), mix(255.0, 170.0, u)];
            for i in 0..3 {
                out.push(mix(bg[i], fg[i], on) as u8);
            }
            out.push((alpha * 255.0) as u8);
        }
    }
    out
}
