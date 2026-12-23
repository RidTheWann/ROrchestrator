//! Embed the dashboard artwork, fonts, styles and scripts. Do not read user files at runtime.
use std::{env, fs, path::PathBuf};

fn main() {
    let mut files = Vec::new();
    for (base, route) in [
        ("ui/fonts", "/ui/fonts"),
        ("ui/providers", "/providers"),
    ] {
        println!("cargo:rerun-if-changed={base}");
        for entry in fs::read_dir(base).unwrap() {
            let item = entry.unwrap();
            let name = item.file_name().into_string().unwrap();
            let mime = match name.rsplit('.').next() {
                Some("png") => "image/png",
                Some("webp") => "image/webp",
                Some("svg") => "image/svg+xml",
                Some("woff2") => "font/woff2",
                _ => continue,
            };
            if !item.file_type().unwrap().is_file() {
                continue;
            }
            let path = format!("/{base}/{name}");
            let url = format!("{route}/{name}");
            files.push(format!("{url:?} => Some(({mime:?},include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"),{path:?})).as_slice())),"));
        }
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    // One script and one style sheet for the dashboard, from a file per page.
    let mut version = 0xcbf2_9ce4_8422_2325_u64;
    for (dir, name, mime) in [("ui/js", "app.js", "text/javascript"), ("ui/css", "app.css", "text/css")] {
        println!("cargo:rerun-if-changed={dir}");
        let mut parts: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
        parts.sort();
        let text: String = parts.iter().map(|p| fs::read_to_string(p).unwrap() + "\n").collect();
        for b in text.bytes() {
            version = (version ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        fs::write(out.join(name), text).unwrap();
        files.push(format!("\"/ui/{name}\" => Some(({mime:?},include_bytes!(concat!(env!(\"OUT_DIR\"),\"/{name}\")).as_slice())),"));
    }
    for file in ["ui/source.css", "ui/forms.css", "ui/agent.css", "ui/theme.js"] {
        println!("cargo:rerun-if-changed={file}");
        for b in fs::read(file).unwrap() {
            version = (version ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    println!("cargo:rustc-env=UI_VERSION={version:x}");
    files.sort();
    fs::write(
        out.join("assets.rs"),
        format!("match path {{ {} _=>None }}", files.join("\n")),
    )
    .unwrap();
}
