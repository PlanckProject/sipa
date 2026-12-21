use std::collections::HashMap;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    println!(
        "cargo:rustc-env=SIPA_TARGET={}",
        std::env::var("TARGET").unwrap()
    );
    println!("cargo:rerun-if-changed=ui/app.slint");
    println!("cargo:rerun-if-changed=ui/slint-project.json");
    println!("cargo:rerun-if-changed=ui/response.slint");
    println!("cargo:rerun-if-changed=ui/preferences.slint");
    println!("cargo:rerun-if-changed=ui/environments.slint");
    println!("cargo:rerun-if-changed=ui/shortcuts.slint");
    println!("cargo:rerun-if-changed=ui/plugins.slint");
    println!("cargo:rerun-if-changed=ui/controls.slint");
    println!("cargo:rerun-if-changed=ui/icons");
    println!("cargo:rerun-if-changed=ui/icons/sipa.svg");

    let mut libraries = HashMap::new();
    libraries.insert("sipa-ui".to_string(), manifest_dir.join("ui"));
    let config = slint_build::CompilerConfiguration::new().with_library_paths(libraries);
    slint_build::compile_with_config("ui/slint-project.json", config)
        .expect("failed to compile Slint UI");

    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_windows_icon(&manifest_dir.join("ui/icons/sipa.svg"));
    }
}

#[cfg(windows)]
fn embed_windows_icon(svg_path: &std::path::Path) {
    use resvg::{tiny_skia, usvg};

    let svg_data = std::fs::read(svg_path).expect("failed to read app icon SVG");
    let tree = usvg::Tree::from_data(&svg_data, &usvg::Options::default())
        .expect("failed to parse app icon SVG");

    let sizes: &[u32] = &[16, 24, 32, 48, 64, 128, 256];
    let mut entries: Vec<(u32, Vec<u8>)> = Vec::with_capacity(sizes.len());

    for &size in sizes {
        let mut pixmap = tiny_skia::Pixmap::new(size, size).expect("valid icon dimensions");
        let sx = size as f32 / tree.size().width();
        let sy = size as f32 / tree.size().height();
        resvg::render(&tree, tiny_skia::Transform::from_scale(sx, sy), &mut pixmap.as_mut());

        let payload = if size >= 128 {
            pixmap.encode_png().expect("failed to encode PNG icon")
        } else {
            encode_dib_icon(&pixmap)
        };
        entries.push((size, payload));
    }

    let res_bytes = build_win32_icon_res(&entries);
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let res_path = out_dir.join("sipa-icon.res");
    std::fs::write(&res_path, res_bytes).expect("failed to write Windows icon .res");
    println!("cargo:rustc-link-arg-bin=sipa-app={}", res_path.display());
}

#[cfg(windows)]
fn encode_dib_icon(pixmap: &resvg::tiny_skia::Pixmap) -> Vec<u8> {
    let w = pixmap.width();
    let h = pixmap.height();
    let and_stride = ((w + 31) / 32) * 4;
    let xor_size = (w * h * 4) as usize;
    let and_size = (and_stride * h) as usize;
    let mut out = Vec::with_capacity(40 + xor_size + and_size);

    // BITMAPINFOHEADER (40 bytes); height is doubled for XOR + AND masks in ICO/RT_ICON.
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&((h * 2) as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bpp
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&((xor_size + and_size) as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    // Bottom-up straight BGRA pixel data.
    let pixels = pixmap.pixels();
    for y in (0..h).rev() {
        let row = (y * w) as usize;
        for x in 0..w {
            let c = pixels[row + x as usize].demultiply();
            out.push(c.blue());
            out.push(c.green());
            out.push(c.red());
            out.push(c.alpha());
        }
    }

    // 1-bit AND mask (bottom-up): set bit where alpha == 0 for legacy callers.
    for y in (0..h).rev() {
        let row = (y * w) as usize;
        let mut mask_row = vec![0u8; and_stride as usize];
        for x in 0..w {
            if pixels[row + x as usize].alpha() == 0 {
                mask_row[(x / 8) as usize] |= 1u8 << (7 - (x % 8));
            }
        }
        out.extend_from_slice(&mask_row);
    }

    out
}

#[cfg(windows)]
fn build_win32_icon_res(entries: &[(u32, Vec<u8>)]) -> Vec<u8> {
    fn write_res_record(buf: &mut Vec<u8>, res_type: u16, res_id: u16, data: &[u8]) {
        buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
        buf.extend_from_slice(&32u32.to_le_bytes()); // header size
        buf.extend_from_slice(&0xFFFFu16.to_le_bytes());
        buf.extend_from_slice(&res_type.to_le_bytes());
        buf.extend_from_slice(&0xFFFFu16.to_le_bytes());
        buf.extend_from_slice(&res_id.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
        buf.extend_from_slice(&0x1030u16.to_le_bytes()); // MOVEABLE | PURE | DISCARDABLE
        buf.extend_from_slice(&0x0409u16.to_le_bytes()); // en-US
        buf.extend_from_slice(&0u32.to_le_bytes()); // Version
        buf.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
        buf.extend_from_slice(data);
        let pad = (4 - (data.len() % 4)) % 4;
        buf.resize(buf.len() + pad, 0);
    }

    let mut res = Vec::new();
    // 32-byte Win32 .res file header (empty resource marker).
    res.extend_from_slice(&0u32.to_le_bytes());
    res.extend_from_slice(&32u32.to_le_bytes());
    res.extend_from_slice(&0xFFFFu16.to_le_bytes());
    res.extend_from_slice(&0u16.to_le_bytes());
    res.extend_from_slice(&0xFFFFu16.to_le_bytes());
    res.extend_from_slice(&0u16.to_le_bytes());
    res.extend_from_slice(&[0u8; 16]);

    // Write each RT_ICON (type = 3) with ordinal IDs 1..=N.
    for (idx, (_, payload)) in entries.iter().enumerate() {
        write_res_record(&mut res, 3, (idx + 1) as u16, payload);
    }

    // Build RT_GROUP_ICON (type = 14) with ordinal ID = 1.
    let mut group = Vec::with_capacity(6 + entries.len() * 14);
    group.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    group.extend_from_slice(&1u16.to_le_bytes()); // idType = ICON
    group.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for (idx, (size, payload)) in entries.iter().enumerate() {
        let dim = if *size >= 256 { 0u8 } else { *size as u8 };
        group.push(dim); // bWidth
        group.push(dim); // bHeight
        group.push(0); // bColorCount
        group.push(0); // bReserved
        group.extend_from_slice(&1u16.to_le_bytes()); // wPlanes
        group.extend_from_slice(&32u16.to_le_bytes()); // wBitCount
        group.extend_from_slice(&(payload.len() as u32).to_le_bytes()); // dwBytesInRes
        group.extend_from_slice(&((idx + 1) as u16).to_le_bytes()); // nID
    }
    write_res_record(&mut res, 14, 1, &group);

    res
}
