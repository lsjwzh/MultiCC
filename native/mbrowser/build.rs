use sha1::{Digest, Sha1};
use std::fs;
use std::path::Path;

fn main() {
    let src_dir = Path::new("src");
    println!("cargo:rerun-if-changed=src");
    let mut files: Vec<String> = Vec::new();
    if let Ok(entries) = fs::read_dir(src_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".rs") && name != "version.rs" {
                println!("cargo:rerun-if-changed=src/{name}");
                files.push(name);
            }
        }
    }
    files.sort();
    let mut hasher = Sha1::new();
    for name in &files {
        if let Ok(bytes) = fs::read(src_dir.join(name)) {
            hasher.update(name.as_bytes());
            hasher.update(b"\0");
            hasher.update(&bytes);
            hasher.update(b"\0");
        }
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(12);
    for b in &digest[..6] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    println!("cargo:rustc-env=MBROWSER_CODE_VERSION={hex}");
}
