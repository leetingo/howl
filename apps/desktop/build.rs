//! Gives Howl.exe its icon: resource 1, which Explorer, the Start menu
//! shortcut and NSH's window class show. The GNU toolchain's windres
//! compiles it; set WINDRES to use another.

use std::env::var;
use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo::rerun-if-changed=windows");
    println!("cargo::rerun-if-env-changed=WINDRES");
    if var("CARGO_CFG_TARGET_OS").unwrap() != "windows" {
        return;
    }
    let arch = var("CARGO_CFG_TARGET_ARCH").unwrap();
    let windres = var("WINDRES").unwrap_or_else(|_| format!("{arch}-w64-mingw32-windres"));
    let out = Path::new(&var("OUT_DIR").unwrap()).join("icon.o");
    let status = Command::new(&windres)
        .args(["--input-format", "rc", "--output-format", "coff", "-o"])
        .arg(&out)
        .arg("windows/Howl.rc")
        .status()
        .unwrap_or_else(|e| panic!("{windres}: {e}"));
    assert!(status.success(), "{windres} failed");
    // An object, not a library: the linker keeps all of it, though no code
    // refers to the icon.
    println!("cargo::rustc-link-arg-bins={}", out.display());
}
