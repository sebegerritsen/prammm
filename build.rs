//! Puts the Prammm logo (assets/prammm.ico) into the exe files, for Explorer and the taskbar.
fn main() {
    println!("cargo:rerun-if-changed=assets/prammm.ico");
    // Resources are compiled with Windows' own tools, so only when building on Windows.
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/prammm.ico")
            .compile()
            .expect("cannot add the icon to the exe files");
    }
}
