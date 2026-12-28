//! Embeds the bundled third-party skills (third_party/<bundle>/skills/**)
//! into the daemon binary so they can be seeded on first start/update
//! without network access. Emits BUNDLED_SKILL_FILES: (bundle, relpath,
//! bytes) where relpath is relative to the bundle's skills/ folder.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            walk(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let third_party = manifest_dir.join("../../third_party");
    println!("cargo:rerun-if-changed={}", third_party.display());

    // (bundle name, pinned source label shown in the UI)
    let bundles = [
        ("ponytail", "bundled:ponytail@c018488"),
        ("caveman", "bundled:caveman@95227c7"),
    ];
    let mut code = String::from(
        "pub static BUNDLED_SKILL_FILES: &[(&str, &str, &[u8])] = &[\n",
    );
    for (bundle, source) in bundles {
        let skills_dir = third_party.join(bundle).join("skills");
        let mut files = Vec::new();
        walk(&skills_dir, &mut files);
        for file in files {
            let rel = file
                .strip_prefix(&skills_dir)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let _ = writeln!(
                code,
                "    ({source:?}, {rel:?}, include_bytes!({:?})),",
                file.to_string_lossy()
            );
        }
    }
    code.push_str("];\n");

    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("bundled_skills.rs");
    std::fs::write(out, code).unwrap();
}
