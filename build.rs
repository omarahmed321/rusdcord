//! Gives the Windows .exe the rusdcord icon, so Explorer, the taskbar and the
//! Start menu show the mark instead of a blank program icon. Nothing to do
//! anywhere else: Linux takes its icon from the desktop file.

fn main() {
    println!("cargo:rerun-if-changed=assets/rusdcord.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/rusdcord.ico");
        // A missing resource compiler costs the icon, not the build.
        if let Err(e) = res.compile() {
            println!("cargo:warning=no icon in the .exe: {e}");
        }
    }
}
