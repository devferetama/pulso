//! Draws egui meshes on the processor. The taskbar strip and the widget are small and change once
//! per second, so this costs little and saves loading the graphics driver in the background.
use eframe::egui::{
    Color32, Rect, TextureId, TexturesDelta,
    epaint::{ClippedPrimitive, ColorImage, ImageData, Primitive, Vertex},
};
use std::collections::HashMap;

#[derive(Default)]
pub struct Raster {
    textures: HashMap<TextureId, ColorImage>,
}

/// Vertices are snapped to this fraction of a pixel, so that edges are computed exactly and two
/// triangles that share one never paint the same pixel twice.
const SUB: f32 = 256.0;

type Fixed = (i64, i64);

fn cross(a: Fixed, b: Fixed, p: Fixed) -> i64 {
    (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0)
}

/// Which of the two triangles that share an edge owns the pixels exactly on it.
fn owns(a: Fixed, b: Fixed) -> bool {
    a.1 > b.1 || (a.1 == b.1 && a.0 < b.0)
}

impl Raster {
    /// Applies the texture changes, paints on `out` (rows of premultiplied BGRA);
    /// it must be `width * height` long and is cleared first.
    pub fn paint(
        &mut self,
        mut delta: TexturesDelta,
        prims: &[ClippedPrimitive],
        ppp: f32,
        width: usize,
        height: usize,
        out: &mut [u32],
    ) {
        for (id, changes) in std::mem::take(&mut delta.set) {
            for change in changes {
                let ImageData::Color(image) = change.image;
                match change.pos {
                    None => drop(self.textures.insert(id, (*image).clone())),
                    Some([x, y]) => {
                        let Some(to) = self.textures.get_mut(&id) else { continue };
                        let (w, [iw, ih]) = (to.width(), image.resolution());
                        if x + iw > w || y + ih > to.height() {
                            continue;
                        }
                        for row in 0..ih {
                            let at = (y + row) * w + x;
                            to.pixels_mut()[at..at + iw].copy_from_slice(&image.pixels()[row * iw..(row + 1) * iw]);
                        }
                    }
                }
            }
        }
        out.fill(0);
        for prim in prims {
            let Primitive::Mesh(mesh) = &prim.primitive else { continue };
            let Some(texture) = self.textures.get(&mesh.texture_id) else { continue };
            let clip = clip(prim.clip_rect, ppp, width, height);
            for t in mesh.indices.as_chunks::<3>().0 {
                let [a, b, c] = t.map(|i| mesh.vertices[i as usize]);
                triangle([a, b, c], texture, ppp, clip, width, out);
            }
        }
        for id in std::mem::take(&mut delta.free) {
            self.textures.remove(&id);
        }
    }
}

/// Left, top, right and bottom in pixels.
fn clip(r: Rect, ppp: f32, width: usize, height: usize) -> [i64; 4] {
    let x = |v: f32| ((v * ppp).round() as i64).clamp(0, width as i64);
    let y = |v: f32| ((v * ppp).round() as i64).clamp(0, height as i64);
    [x(r.min.x), y(r.min.y), x(r.max.x), y(r.max.y)]
}

fn triangle(mut v: [Vertex; 3], texture: &ColorImage, ppp: f32, clip: [i64; 4], width: usize, out: &mut [u32]) {
    if v.iter().any(|v| !v.pos.is_finite()) {
        return;
    }
    let fix = |v: &Vertex| ((v.pos.x * ppp * SUB).round() as i64, (v.pos.y * ppp * SUB).round() as i64);
    let mut p = [fix(&v[0]), fix(&v[1]), fix(&v[2])];
    let mut area = cross(p[0], p[1], p[2]);
    if area == 0 {
        return;
    }
    if area < 0 {
        v.swap(1, 2);
        p.swap(1, 2);
        area = -area;
    }
    let one = SUB as i64;
    let (xs, ys) = (p.map(|p| p.0), p.map(|p| p.1));
    let (min_x, max_x) = (*xs.iter().min().unwrap(), *xs.iter().max().unwrap());
    let (min_y, max_y) = (*ys.iter().min().unwrap(), *ys.iter().max().unwrap());
    let (x0, x1) = ((min_x / one).max(clip[0]), (max_x / one + 1).min(clip[2]));
    let (y0, y1) = ((min_y / one).max(clip[1]), (max_y / one + 1).min(clip[3]));
    // The edge opposite to each vertex gives its weight.
    let edges = [(p[1], p[2]), (p[2], p[0]), (p[0], p[1])];
    let bias = edges.map(|(a, b)| if owns(a, b) { 0 } else { -1 });
    let colors = v.map(|v| v.color.to_array().map(f32::from));
    let flat = v[0].uv == v[1].uv && v[1].uv == v[2].uv;
    let texel = sample(texture, v[0].uv.x, v[0].uv.y);
    let plain = flat && v[0].color == v[1].color && v[1].color == v[2].color;
    let solid: [f32; 4] = std::array::from_fn(|i| colors[0][i] * texel[i] / 255.0);
    for y in y0..y1 {
        for x in x0..x1 {
            let at = (x * one + one / 2, y * one + one / 2);
            let w = edges.map(|(a, b)| cross(a, b, at));
            if (0..3).any(|i| w[i] + bias[i] < 0) {
                continue;
            }
            let color = if plain {
                solid
            } else {
                let w = w.map(|w| w as f32 / area as f32);
                let mix = |a: f32, b: f32, c: f32| a * w[0] + b * w[1] + c * w[2];
                let texel = if flat {
                    texel
                } else {
                    sample(texture, mix(v[0].uv.x, v[1].uv.x, v[2].uv.x), mix(v[0].uv.y, v[1].uv.y, v[2].uv.y))
                };
                std::array::from_fn(|i| mix(colors[0][i], colors[1][i], colors[2][i]) * texel[i] / 255.0)
            };
            blend(&mut out[y as usize * width + x as usize], color);
        }
    }
}

/// Bilinear, like the graphics card would.
fn sample(t: &ColorImage, u: f32, v: f32) -> [f32; 4] {
    let (w, h) = (t.width(), t.height());
    let (x, y) = (u * w as f32 - 0.5, v * h as f32 - 0.5);
    let (fx, fy) = (x - x.floor(), y - y.floor());
    let px = |x: f32, y: f32| -> Color32 {
        let x = (x.max(0.0) as usize).min(w - 1);
        let y = (y.max(0.0) as usize).min(h - 1);
        t.pixels()[y * w + x]
    };
    let (x, y) = (x.floor(), y.floor());
    let near = [px(x, y), px(x + 1.0, y), px(x, y + 1.0), px(x + 1.0, y + 1.0)].map(|c| c.to_array());
    let part = [(1.0 - fx) * (1.0 - fy), fx * (1.0 - fy), (1.0 - fx) * fy, fx * fy];
    std::array::from_fn(|i| (0..4).map(|n| near[n][i] as f32 * part[n]).sum())
}

fn blend(to: &mut u32, color: [f32; 4]) {
    let [b, g, r, a] = to.to_le_bytes();
    let keep = 1.0 - color[3] / 255.0;
    let over = |new: f32, old: u8| (new + old as f32 * keep + 0.5).min(255.0) as u8;
    *to = u32::from_le_bytes([over(color[2], b), over(color[1], g), over(color[0], r), over(color[3], a)]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{self, pos2, vec2};

    fn draw(add: impl Fn(&egui::Painter), size: usize) -> Vec<u32> {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(size as f32, size as f32))),
            ..Default::default()
        };
        let out = ctx.run_ui(input, |ui| add(ui.painter()));
        let prims = ctx.tessellate(out.shapes, 1.0);
        let mut px = vec![0; size * size];
        Raster::default().paint(out.textures_delta, &prims, 1.0, size, size, &mut px);
        px
    }

    #[test]
    fn translucent_fills_have_no_seams() {
        let fill = Color32::from_white_alpha(100);
        let px = draw(
            |p| {
                p.rect_filled(Rect::from_min_max(pos2(4.0, 4.0), pos2(28.0, 28.0)), 6.0, fill);
            },
            32,
        );
        // Every pixel well inside is painted exactly once.
        for y in 11..21 {
            for x in 6..26 {
                assert_eq!(px[y * 32 + x], 0x64646464, "{x},{y}");
            }
        }
        assert_eq!(px[0], 0);
    }

    #[test]
    fn text_is_drawn_and_premultiplied() {
        let font = egui::FontId::proportional(20.0);
        let px = draw(
            |p| {
                p.text(pos2(4.0, 4.0), egui::Align2::LEFT_TOP, "88", font.clone(), Color32::from_rgb(255, 0, 0));
            },
            32,
        );
        assert!(px.iter().filter(|p| **p >> 24 > 200).count() > 20);
        assert!(px.iter().all(|p| p >> 16 & 255 <= p >> 24 && p & 0xffff == 0));
    }
}
