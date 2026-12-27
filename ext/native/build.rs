use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=worker-command.rs");
    let mut rustc = Command::new(env::var_os("RUSTC").unwrap());
    rustc
        .args(["worker-command.rs", "--edition=2024", "--target"])
        .arg(env::var_os("TARGET").unwrap())
        .args(["-C", "opt-level=s", "-C", "strip=debuginfo"]);
    if let Some(linker) = env::var_os("RUSTC_LINKER") {
        let mut flag = std::ffi::OsString::from("linker=");
        flag.push(linker);
        rustc.arg("-C").arg(flag);
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("worker-command.bin");
    assert!(
        rustc.arg("-o").arg(out).status().unwrap().success(),
        "build worker command guard"
    );
}
