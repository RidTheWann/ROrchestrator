fn main() {
    // Commands that are named here need a permission: see `capabilities`.
    let commands = tauri_build::AppManifest::new().commands(&["browser"]);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(commands)).expect("the program is packaged wrongly");
}
