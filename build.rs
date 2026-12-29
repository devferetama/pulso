#[cfg(windows)]
#[path = "src/icon.rs"]
mod icon;

/// An .ico file with 32-bit BMP entries.
#[cfg(windows)]
fn ico(sizes: &[u32]) -> Vec<u8> {
    let (mut dir, mut body) = (Vec::new(), Vec::new());
    dir.extend([0, 0, 1, 0]);
    dir.extend((sizes.len() as u16).to_le_bytes());
    for &s in sizes {
        let start = body.len();
        for v in [40, s, s * 2, 1 | (32 << 16), 0, 0, 0, 0, 0, 0] {
            body.extend(v.to_le_bytes());
        }
        let px = icon::rgba(s);
        for row in px.chunks((s * 4) as usize).rev() {
            for p in row.chunks(4) {
                body.extend([p[2], p[1], p[0], p[3]]);
            }
        }
        body.resize(body.len() + (s.div_ceil(32) * 4 * s) as usize, 0);
        let dim = if s == 256 { 0 } else { s as u8 };
        dir.extend([dim, dim, 0, 0, 1, 0, 32, 0]);
        dir.extend(((body.len() - start) as u32).to_le_bytes());
        dir.extend(((6 + 16 * sizes.len() + start) as u32).to_le_bytes());
    }
    dir.extend(body);
    dir
}

fn main() {
    println!("cargo:rerun-if-changed=src/icon.rs");
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        windows_resources();
    }
}

#[cfg(windows)]
fn windows_resources() {
    let path = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("pulso.ico");
    std::fs::write(&path, ico(&[16, 24, 32, 48, 256])).unwrap();
    winresource::WindowsResource::new()
        .set_icon(path.to_str().unwrap())
        .set("ProductName", "Pulso")
        .set("FileDescription", "Pulso, monitor del PC")
        .compile()
        .unwrap();
}
