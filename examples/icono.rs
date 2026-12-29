//! Writes the app icon as a 1024 px PNG, for the macOS bundle.
//! `cargo run --example icono -- <file.png>`
#[path = "../src/icon.rs"]
mod icon;

fn main() {
    let path = std::env::args().nth(1).expect("falta el archivo de salida");
    let mut e = png::Encoder::new(std::fs::File::create(path).unwrap(), 1024, 1024);
    e.set_color(png::ColorType::Rgba);
    e.write_header().unwrap().write_image_data(&icon::rgba(1024)).unwrap();
}
