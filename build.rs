//! Gives mirrorcaster.exe its icon: the one Explorer, the taskbar and shortcuts show.
//!
//! The icon in the window's title bar is set separately, when the window is created.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");

    #[cfg(windows)]
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/icon.ico");
        // A missing resource compiler should cost the icon, not the build.
        if let Err(error) = resource.compile() {
            println!("cargo:warning=mirrorcaster.exe has no icon: {error}");
        }
    }
}
