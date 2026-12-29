use std::{env, path::PathBuf};
fn main() {
    if env::var_os("CARGO_FEATURE_NATIVE").is_some()
        && env::var("TARGET").unwrap_or_default().contains("windows")
    {
        build_ocr();
    }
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
