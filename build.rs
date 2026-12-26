use std::{env, path::PathBuf, process::Command};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/app.rc");
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("app.res");
    let compile = |tool: &str| {
        Command::new(tool)
            .arg("/FO")
            .arg(&output)
            .arg("assets/app.rc")
            .status()
    };
    let status = compile("llvm-rc")
        .or_else(|_| compile("rc"))
        .expect("Install llvm-rc or the Windows SDK");
    assert!(status.success(), "Failed to compile the Windows icon");
    println!("cargo:rustc-link-arg-bins={}", output.display());
}
