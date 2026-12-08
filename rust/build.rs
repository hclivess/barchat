// Windows: the icon and the version resource (Explorer's Details tab, the file properties).
fn main() {
    println!("cargo:rerun-if-changed=../icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        if std::path::Path::new("../icon.ico").exists() {
            res.set_icon("../icon.ico");
        }
        res.set("ProductName", "barchat")
            .set("FileDescription", "barchat - Beyond All Reason lobby chat")
            .set("CompanyName", "hclivess")
            .set("LegalCopyright", "Copyright (c) 2026 hclivess, MIT licence")
            .set("OriginalFilename", "barchat.exe");
        if let Err(e) = res.compile() {
            println!("cargo:warning=no Windows resources: {e}");
        }
    }
}
