use std::path::PathBuf;

fn main() {
    slint_build::compile("ui/main.slint").expect("compile the Slint UI");

    // Embed the Qingsun application icon in the Windows executable.
    //
    // `assets/qingsun.res` is produced from `assets/qingsun.rc` (which names
    // `qingsun.ico`, the multi-size icon also used for the runtime window and
    // taskbar icon) by the Windows SDK resource compiler. Linking it through
    // rustc's `link-arg` gives Explorer and file properties the same falcon
    // mark without adding a build-dependency crate.
    #[cfg(target_os = "windows")]
    {
        let manifest_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
        let res = manifest_dir.join("assets").join("qingsun.res");
        println!("cargo:rerun-if-changed=assets/qingsun.rc");
        println!("cargo:rerun-if-changed=assets/qingsun.ico");
        if res.exists() {
            println!("cargo:rerun-if-changed=assets/qingsun.res");
            println!("cargo:rustc-link-arg-bins={}", res.display());
        } else {
            println!(
                "cargo:warning=assets/qingsun.res not found; the executable will use the default icon"
            );
        }
    }
}
