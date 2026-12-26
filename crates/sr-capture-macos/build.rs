fn main() {
    println!("cargo:rerun-if-changed=src/sck_shim.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    cc::Build::new()
        .file("src/sck_shim.m")
        .flag("-fobjc-arc")
        .compile("sr_sck_shim");
    for framework in [
        "Foundation",
        "CoreGraphics",
        "CoreMedia",
        "CoreVideo",
        "IOSurface",
        "ScreenCaptureKit",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
