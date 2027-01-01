fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    winresource::WindowsResource::new()
        .set_icon("assets/icon.ico")
        .set("ProductName", "Rustich")
        .set("FileDescription", "Rustich")
        .set("OriginalFilename", "rustich.exe")
        .set("LegalCopyright", "MIT licensed")
        .compile()
        .expect("could not embed the Windows icon");
}
