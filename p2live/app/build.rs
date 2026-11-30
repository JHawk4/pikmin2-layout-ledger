//! Packs the part of CaveGen3's game data the app needs (the vanilla game) into a zip that is
//! built into the executable, and gives the Windows exe its icon.

use std::io::Write;
use std::path::{Path, PathBuf};

fn data_dir() -> PathBuf {
    println!("cargo:rerun-if-env-changed=CAVEGEN3_DATA");
    if let Some(d) = std::env::var_os("CAVEGEN3_DATA") {
        return d.into();
    }
    // the checkout cargo made for the pinned revision
    let manifest = std::fs::read_to_string("Cargo.toml").expect("Cargo.toml");
    let rev = manifest.split("CaveGen3\", rev = \"").nth(1).map(|s| &s[..7]).expect("the CaveGen3 revision in Cargo.toml");
    let home = std::env::var_os("CARGO_HOME").map(PathBuf::from).or_else(|| std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(|h| PathBuf::from(h).join(".cargo"))).expect("cargo home");
    let checkouts = home.join("git").join("checkouts");
    for e in std::fs::read_dir(&checkouts).unwrap_or_else(|e| panic!("{}: {e}", checkouts.display())).flatten() {
        if e.file_name().to_string_lossy().to_lowercase().starts_with("cavegen3-") {
            let d = e.path().join(rev).join("data");
            if d.is_dir() {
                return d;
            }
        }
    }
    panic!("CaveGen3's data was not found under {} (set CAVEGEN3_DATA)", checkouts.display());
}

fn add(zip: &mut zip::ZipWriter<std::fs::File>, root: &Path, dir: &Path) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            add(zip, root, &p);
        } else {
            let name = p.strip_prefix(root).unwrap().to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/");
            let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            zip.start_file(name, opts).unwrap();
            zip.write_all(&std::fs::read(&p).unwrap()).unwrap();
        }
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    let data = data_dir();
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("cavegen3-data.zip");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&out).unwrap());
    add(&mut zip, &data, &data.join("resources"));
    add(&mut zip, &data, &data.join("assets").join("pikmin2"));
    zip.finish().unwrap();

    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=assets/icon.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "Layout Lens");
        res.set("FileDescription", "Layout Lens");
        res.compile().expect("the exe icon");
    }
}
