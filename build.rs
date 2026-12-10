//! Embeds the manifest and turns the service tiles (rendered from the mockup) into premultiplied BGRA.
use std::io::Write;

fn main() {
    let dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let manifest = dir.join("lista.manifest");
    println!("cargo:rerun-if-changed=lista.manifest");
    println!("cargo:rerun-if-changed=assets");
    println!("cargo:rustc-link-arg-bin=lista=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bin=lista=/MANIFESTINPUT:{}", manifest.display());

    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let mut code = String::from("pub const TILES: &[(&str, u32, &[u8])] = &[\n");
    for key in ["claude", "codex", "antigravity"] {
        for px in [16u32, 20, 24, 28, 32] {
            let src = dir.join("assets").join(format!("tile-{key}-{px}.png"));
            let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&src).unwrap()));
            let mut reader = dec.read_info().unwrap();
            let mut buf = vec![0; reader.output_buffer_size().unwrap()];
            let info = reader.next_frame(&mut buf).unwrap();
            assert_eq!((info.width, info.height, info.color_type), (px, px, png::ColorType::Rgba), "{}", src.display());
            let mut bgra = Vec::with_capacity(buf.len());
            for p in buf[..(px * px * 4) as usize].chunks_exact(4) {
                let a = p[3] as u32;
                let pm = |c: u8| ((c as u32 * a + 127) / 255) as u8;
                bgra.extend_from_slice(&[pm(p[2]), pm(p[1]), pm(p[0]), p[3]]);
            }
            let name = format!("tile-{key}-{px}.bgra");
            std::fs::File::create(out.join(&name)).unwrap().write_all(&bgra).unwrap();
            code += &format!("    ({key:?}, {px}, include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{name}\"))),\n");
        }
    }
    code += "];\n";
    std::fs::write(out.join("tiles.rs"), code).unwrap();
}
