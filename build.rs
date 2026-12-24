//! Packs the icons into the program.
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets");
    let out = std::env::var("OUT_DIR").expect("cargo sets OUT_DIR");
    let done = Command::new("glib-compile-resources")
        .args(["--sourcedir=assets/icons", &format!("--target={out}/icons.gresource"), "assets/icons.gresource.xml"])
        .status()
        .expect("glib-compile-resources is missing (package glib2-devel)");
    assert!(done.success(), "the icons could not be packed");
}
