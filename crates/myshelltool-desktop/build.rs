use std::{env, fs, path::PathBuf};

fn main() {
    const ICON: &str = "../../src-tauri/icons/icon.ico";

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={ICON}");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || env::var_os("CARGO_FEATURE_DESKTOP").is_none()
    {
        return;
    }

    let resource = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo must set OUT_DIR"))
        .join("myshelltool-icon.rc");
    // GPUI's Windows backend loads icon group 1 from the executable for its window class.
    fs::write(&resource, format!("1 ICON \"{ICON}\"\n"))
        .expect("failed to write the Windows application icon resource");
    embed_resource::compile_for(&resource, ["myshelltool-desktop"], embed_resource::NONE)
        .manifest_required()
        .expect("failed to embed the Windows application icon");
}
