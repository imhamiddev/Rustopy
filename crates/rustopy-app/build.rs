fn main() {
    slint_build::compile("ui/app.slint").expect("Slint UI failed to compile");

    // Embed the application icon and version info into the Windows executable.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/rustopy.ico");
        res.set("ProductName", "Rustopy");
        res.set("FileDescription", "Rustopy - fast file copy and move");
        res.set("LegalCopyright", "GPL-3.0-only");
        if let Err(e) = res.compile() {
            println!("cargo:warning=could not embed Windows resources: {e}");
        }
    }
    println!("cargo:rerun-if-changed=assets/rustopy.ico");
}
