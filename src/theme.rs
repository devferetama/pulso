//! Colours, fonts and Spanish number formatting.
use eframe::egui::{self, Color32, FontData, FontDefinitions, FontFamily, FontId};

const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

pub const PAGE: Color32 = hex(0x0d1015);
pub const CARD: Color32 = hex(0x161a22);
pub const RAISED: Color32 = hex(0x212733);
pub const LINE: Color32 = hex(0x2a303c);
pub const INK: Color32 = hex(0xeef1f6);
pub const MUTED: Color32 = hex(0x98a1b0);

// Categorical slots, validated in this order against CARD.
pub const CPU: Color32 = hex(0x338ced);
pub const GPU: Color32 = hex(0xe76624);
pub const MEM: Color32 = hex(0x00a888);
pub const READ: Color32 = hex(0xd28e05);
pub const WRITE: Color32 = hex(0xe24d8b);
pub const DOWN: Color32 = hex(0x0aac23);
pub const UP: Color32 = hex(0x9887ef);

pub const GOOD: Color32 = hex(0x0aac23);
pub const WARN: Color32 = hex(0xfbb315);
pub const BAD: Color32 = hex(0xe5484a);

pub fn font(size: f32) -> FontId {
    FontId::proportional(size)
}
pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let dir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let mut bold_stack = fonts.families[&FontFamily::Proportional].clone();
    for (name, file, is_bold) in [("segoe", "segoeui.ttf", false), ("segoe-sb", "seguisb.ttf", true)] {
        if let Ok(bytes) = std::fs::read(format!("{dir}\\Fonts\\{file}")) {
            fonts.font_data.insert(name.into(), FontData::from_owned(bytes).into());
            if is_bold {
                bold_stack.insert(0, name.into());
            } else {
                fonts.families.get_mut(&FontFamily::Proportional).unwrap().insert(0, name.into());
            }
        }
    }
    fonts.families.insert(FontFamily::Name("bold".into()), bold_stack);
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        let v = &mut s.visuals;
        v.override_text_color = Some(INK);
        v.panel_fill = PAGE;
        v.window_fill = RAISED;
        v.window_stroke = egui::Stroke::new(1.0, LINE);
        v.extreme_bg_color = CARD;
        v.selection.bg_fill = CPU.gamma_multiply(0.55);
        v.widgets.inactive.weak_bg_fill = RAISED;
        // Checkboxes, radio buttons and slider rails need to stand out from the card.
        v.widgets.inactive.bg_fill = hex(0x465064);
        s.spacing.button_padding = egui::vec2(12.0, 6.0);
        s.interaction.selectable_labels = false;
        for f in s.text_styles.values_mut() {
            f.size = f.size.max(13.5);
        }
    });
}

/// Decimal comma, as in Chile.
pub fn num(v: f64, decimals: usize) -> String {
    format!("{v:.decimals$}").replace('.', ",")
}
pub fn pct(v: f32) -> String {
    format!("{v:.0}%")
}
pub fn bytes(v: f64) -> String {
    let (mut v, mut unit) = (v.max(0.0), 0);
    while v >= 1000.0 && unit < 4 {
        v /= 1024.0;
        unit += 1;
    }
    let decimals = if unit == 0 || v >= 100.0 { 0 } else { 1 };
    format!("{} {}", num(v, decimals), ["B", "KB", "MB", "GB", "TB"][unit])
}
pub fn rate(v: f32) -> String {
    format!("{}/s", bytes(v as f64))
}
pub fn duration(s: u64) -> String {
    let (d, h, m) = (s / 86400, s / 3600 % 24, s / 60 % 60);
    if d > 0 {
        format!("{d} d {h} h")
    } else if h > 0 {
        format!("{h} h {m} min")
    } else {
        format!("{m} min")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formats() {
        assert_eq!(bytes(0.0), "0 B");
        assert_eq!(bytes(1536.0), "1,5 KB");
        assert_eq!(bytes(1000.0 * 1024.0 * 1024.0), "1,0 GB");
        assert_eq!(duration(59), "0 min");
        assert_eq!(duration(90_000), "1 d 1 h");
    }
}
