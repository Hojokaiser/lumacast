fn main() {
    slint_build::compile("ui/app.slint").expect("Slint UI failed to compile");

    // Windows: icon and version info in the .exe.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=windows/lumacast.ico");
        println!("cargo:rerun-if-changed=../../VERSION");
        let version = std::fs::read_to_string("../../VERSION").expect("VERSION is missing");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("windows/lumacast.ico")
            .set("ProductName", "LumaCast")
            .set("FileDescription", "LumaCast Miracast receiver")
            .set("FileVersion", version.trim())
            .set("ProductVersion", version.trim())
            .set("CompanyName", "LumaCast");
        res.compile().expect("Windows resources failed to compile");
    }
}
