use std::{env, fs, path::PathBuf, process::Command};

fn run(cmd: &mut Command) {
    let status = cmd
        .status()
        .unwrap_or_else(|e| panic!("Cannot run {cmd:?}: {e}"));
    assert!(status.success(), "Resource compilation failed: {cmd:?}");
}

fn main() {
    println!("cargo:rerun-if-changed=assets/StoneMeshViewer.ico");
    println!("cargo:rerun-if-changed=assets/StoneMeshViewer.rc");
    println!("cargo:rerun-if-changed=THIRD-PARTY.txt");
    println!("cargo:rerun-if-changed=Cargo.toml");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let rc = out.join("StoneMeshViewer.rc");
    let res = out.join("StoneMeshViewer.res");
    let version = env!("CARGO_PKG_VERSION");
    let numeric = format!(
        "{},{},{},0",
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH")
    );
    fs::write(
        &rc,
        include_str!("assets/StoneMeshViewer.rc")
            .replace("@NUMERIC@", &numeric)
            .replace("@VERSION@", version),
    )
    .unwrap();
    run(Command::new("llvm-rc")
        .args(["/no-preprocess", "/FO"])
        .arg(&res)
        .arg(&rc));

    let resource = if env::var("CARGO_CFG_TARGET_ENV").unwrap() == "gnu" {
        // GNU ld expects a COFF object, not the .res accepted by link.exe.
        let obj = out.join("StoneMeshViewer.obj");
        let cvtres = PathBuf::from(env::var_os("WINDIR").unwrap())
            .join(r"Microsoft.NET\Framework64\v4.0.30319\cvtres.exe");
        run(Command::new(cvtres)
            .args(["/NOLOGO", "/MACHINE:X64"])
            .arg(format!("/OUT:{}", obj.display()))
            .arg(&res));
        obj
    } else {
        res
    };
    println!(
        "cargo:rustc-link-arg-bin=StoneMeshViewer={}",
        resource.display()
    );
}
