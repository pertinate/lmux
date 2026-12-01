//! Gives the Windows program its icon.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../dist/windows.rc");
    println!("cargo:rerun-if-changed=../../dist/lmux.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("../../dist/windows.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("embedding the icon");
    }
}
