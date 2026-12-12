//! Embed the selected lens icon (variant 2) into the Windows exe.
fn main() {
    #[cfg(windows)]
    {
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/app.ico");
        res.set("ProductName", "Aqara G4 for Windows");
        res.set("FileDescription", "Aqara G4 for Windows");
        if let Err(e) = res.compile() {
            println!("cargo:warning=winres failed: {e}");
        }
    }
    println!("cargo:rerun-if-changed=assets/app.ico");
}
