fn main() {
    // The installer ships the engine programs staged under sidecars/ (tauri.conf.json, bundle.resources; docs/desktop.md).
    // A release build without them would install a hub with no llama-server beside it, so it stops here instead. Debug
    // builds and tests do not need them: the staged folders hold only their notes then.
    if std::env::var("PROFILE").as_deref() == Ok("release") {
        let dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
        let server = if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
            "llama-server.exe"
        } else {
            "llama-server"
        };
        let staged = dir.join("sidecars").join("engines").join("llama.cpp").join(server);
        if !staged.is_file() {
            panic!(
                "a release build needs the engine programs staged in desktop-app/sidecars/engines/: run \
                 `model-mistress engines install-sidecars --dir desktop-app/sidecars` after building the hub (no {} yet; \
                 docs/desktop.md)",
                staged.display()
            );
        }
    }
    tauri_build::build()
}
