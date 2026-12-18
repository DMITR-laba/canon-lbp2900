use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app.ico");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let obj_path = out_dir.join("app_icon.o");
    let rc_path = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets/app.rc");

    let status = Command::new("windres")
        .arg("-i")
        .arg(&rc_path)
        .arg("-o")
        .arg(&obj_path)
        .status()
        .expect("Failed to execute windres.exe");
    assert!(status.success(), "windres failed compiling app.rc");

    println!("cargo:rustc-link-arg-bins={}", obj_path.display());
}
