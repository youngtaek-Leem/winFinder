use std::{env, fs, path::PathBuf};

fn word(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}
fn dword(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}
fn read_u16(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(data[at..at + 2].try_into().unwrap())
}
fn read_u32(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}
fn resource(out: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
    dword(out, data.len() as u32);
    dword(out, 32);
    word(out, 0xffff);
    word(out, kind);
    word(out, 0xffff);
    word(out, id);
    dword(out, 0);
    word(out, 0x1030);
    word(out, 0x0409);
    dword(out, 0);
    dword(out, 0);
    out.extend_from_slice(data);
}
fn main() {
    println!("cargo:rerun-if-changed=../../assets/icons/winfinder.ico");
    if !env::var("TARGET")
        .unwrap_or_default()
        .contains("windows-msvc")
    {
        return;
    }
    if env::var_os("CARGO_FEATURE_PORTABLE_WINDOWS").is_some() {
        build_ocr();
    }
    let ico = fs::read("../../assets/icons/winfinder.ico").expect("read application icon");
    assert_eq!((read_u16(&ico, 0), read_u16(&ico, 2)), (0, 1));
    let count = read_u16(&ico, 4);
    let mut res = Vec::new();
    // Every .res file starts with an empty resource header.
    resource(&mut res, 0, 0, &[]);
    let mut group = ico[..6].to_vec();
    for i in 0..count {
        let entry = 6 + usize::from(i) * 16;
        let length = read_u32(&ico, entry + 8) as usize;
        let offset = read_u32(&ico, entry + 12) as usize;
        let data = ico.get(offset..offset + length).expect("valid icon image");
        resource(&mut res, 3, i + 1, data);
        group.extend_from_slice(&ico[entry..entry + 12]);
        word(&mut group, i + 1);
    }
    resource(&mut res, 14, 1, &group);
    while !res.len().is_multiple_of(4) {
        res.push(0);
    }
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("winfinder-icon.res");
    fs::write(&output, res).expect("write icon resource");
    println!("cargo:rustc-link-arg-bin=winFinder={}", output.display());
}

fn build_ocr() {
    for name in [
        "WINFINDER_OCR_NATIVE",
        "WINFINDER_OCR_MODELS",
        "PDFIUM_STATIC_LIB_PATH",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    println!("cargo:rerun-if-changed=src/ocr_bridge.cpp");
    let native = required_dir("WINFINDER_OCR_NATIVE");
    let models = required_dir("WINFINDER_OCR_MODELS");
    let pdfium = required_dir("PDFIUM_STATIC_LIB_PATH");
    assert!(pdfium.join("pdfium.lib").is_file(), "pdfium.lib is missing");
    for language in ["kor", "eng"] {
        let model = models.join(format!("{language}.traineddata"));
        assert!(model.is_file(), "missing OCR model {}", model.display());
        println!("cargo:rerun-if-changed={}", model.display());
    }
    println!("cargo:rustc-env=WINFINDER_OCR_MODELS={}", models.display());
    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .static_crt(true)
        .include(native.join("include"))
        .file("src/ocr_bridge.cpp")
        .compile("winfinder_ocr");
    let libraries = native.join("lib");
    println!("cargo:rustc-link-search=native={}", libraries.display());
    for library in ["tesseract55", "leptonica-1.85.0"] {
        assert!(
            libraries.join(format!("{library}.lib")).is_file(),
            "missing static library {library}"
        );
        println!("cargo:rustc-link-lib=static={library}");
    }
    for library in ["gdi32", "user32", "advapi32", "comdlg32", "shell32"] {
        println!("cargo:rustc-link-lib={library}");
    }
}

fn required_dir(name: &str) -> PathBuf {
    let path = PathBuf::from(env::var_os(name).unwrap_or_else(|| {
        panic!("{name} is required. Run scripts/prepare-search-native.ps1 first.")
    }));
    assert!(
        path.is_absolute() && path.is_dir(),
        "{name} must be an existing absolute directory"
    );
    path
}
