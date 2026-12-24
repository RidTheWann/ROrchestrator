//! Embeds the bundled 9Router `open-sse` bridge scripts compressed with gzip so
//! every binary and desktop installer carries them without loose folders or `node_modules`.
use flate2::{Compression, write::GzEncoder};
use std::{env, fs, io::Write, path::PathBuf};

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::best());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

fn fnv1a_update(mut hash: u64, data: &[u8]) -> u64 {
    for &b in data {
        hash = (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;

    for (src, dst) in [
        ("assets/open-sse-bridge.mjs", "open-sse-bridge.mjs.gz"),
        ("assets/deepseek-pow-worker.mjs", "deepseek-pow-worker.mjs.gz"),
    ] {
        println!("cargo:rerun-if-changed={src}");
        let raw = fs::read(src).unwrap_or_else(|e| panic!("failed to read {src}: {e}"));
        hash = fnv1a_update(hash, &raw);
        let packed = gzip(&raw);
        fs::write(out.join(dst), packed).unwrap_or_else(|e| panic!("failed to write {dst}: {e}"));
    }

    println!("cargo:rustc-env=OPEN_SSE_BRIDGE_VERSION={hash:x}");
}
