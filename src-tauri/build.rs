fn main() {
    let bleed = tauri_build::InlinedPlugin::new().commands(&["request"]);
    tauri_build::try_build(tauri_build::Attributes::new().plugin("bleed", bleed))
        .expect("failed to build Rednow capabilities");
}
