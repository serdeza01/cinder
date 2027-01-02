//! Gives the Windows executable cinder's icon (`assets/cinder.ico`, rendered
//! from `assets/logo.svg`) and its name in Windows (Task Manager, Properties).

fn main() {
    println!("cargo:rerun-if-changed=assets/cinder.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/cinder.ico");
        res.set("FileDescription", "cinder");
        res.set("ProductName", "cinder");
        if let Err(e) = res.compile() {
            // Without the Windows SDK: an exe without icon, but it builds.
            println!("cargo:warning=cinder.exe gets no icon: {e}");
        }
    }
}
