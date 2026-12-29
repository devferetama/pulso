//! Writes the app icon as a 1024 px PNG, for the macOS bundle.
//! `cargo run --example icono -- <file.png>`
#[path = "../src/icon.rs"]
mod icon;

fn main() {
    let path = std::env::args().nth(1).expect("falta el archivo de salida");
    let mut e = png::Encoder::new(std::fs::File::create(path).unwrap(), 1024, 1024);
    e.set_color(png::ColorType::Rgba);
    // macOS icons leave a margin around their shape.
    let mut px = vec![0; 1024 * 1024 * 4];
    for (y, row) in icon::rgba(824).chunks(824 * 4).enumerate() {
        let start = ((y + 100) * 1024 + 100) * 4;
        px[start..start + row.len()].copy_from_slice(row);
    }
    e.write_header().unwrap().write_image_data(&px).unwrap();
}
