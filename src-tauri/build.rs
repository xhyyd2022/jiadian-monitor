fn main() {
    // The lib test host has no Tauri executable manifest; TaskDialogIndirect needs v6.
    if cfg!(all(windows, feature = "webview-bench")) {
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:webview-bench.manifest");
    }
    tauri_build::build()
}
