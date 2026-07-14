use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo provides OUT_DIR"));
    let object = out_dir.join("spacebar.o");
    let archive = out_dir.join("libspacebar_embedded.a");

    let status = Command::new("clang")
        .args(["-c", "vendor/spacebar/src/manifest.m", "-o"])
        .arg(&object)
        .args([
            "-std=c99",
            "-Wall",
            "-DNDEBUG",
            "-DSPACEBAR_EMBEDDED",
            "-O2",
            "-fvisibility=hidden",
            "-mmacosx-version-min=10.13",
            "-F/System/Library/PrivateFrameworks",
        ])
        .status()
        .expect("clang must be available to build vendored Spacebar");
    assert!(status.success(), "failed to compile vendored Spacebar");

    let status = Command::new("ar")
        .arg("crus")
        .arg(&archive)
        .arg(&object)
        .status()
        .expect("ar must be available to archive vendored Spacebar");
    assert!(status.success(), "failed to archive vendored Spacebar");

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=spacebar_embedded");
    println!("cargo:rustc-link-search=framework=/System/Library/PrivateFrameworks");
    for framework in [
        "Carbon",
        "Cocoa",
        "CoreServices",
        "SkyLight",
        "ScriptingBridge",
        "IOKit",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
    println!("cargo:rerun-if-changed=vendor/spacebar/src");
}
