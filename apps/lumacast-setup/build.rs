//! Windows: packs the LumaCast program (`LUMACAST_EXE`, from build-windows.sh) into the setup,
//! deflate-compressed, and gives the setup LumaCast's icon and version.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-env-changed=LUMACAST_EXE");
    println!("cargo:rerun-if-changed=../../VERSION");
    let exe = std::env::var("LUMACAST_EXE").expect("set LUMACAST_EXE to the built lumacast.exe");
    println!("cargo:rerun-if-changed={exe}");
    let program = std::fs::read(&exe).expect("LUMACAST_EXE can't be read");
    let packed = miniz_oxide::deflate::compress_to_vec(&program, 10);
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    std::fs::write(out.join("lumacast.exe.deflate"), packed).unwrap();

    let version = std::fs::read_to_string("../../VERSION").expect("VERSION is missing");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../lumacast/windows/lumacast.ico")
        .set("ProductName", "LumaCast")
        .set("FileDescription", "LumaCast Setup")
        .set("FileVersion", version.trim())
        .set("ProductVersion", version.trim())
        .set("CompanyName", "LumaCast");
    res.compile().expect("Windows resources failed to compile");
}
