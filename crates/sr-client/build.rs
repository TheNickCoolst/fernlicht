fn main() {
    for source in ["window_shim.m", "picker.m", "between.m", "shim.h"] {
        println!("cargo:rerun-if-changed=src/{source}");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    cc::Build::new()
        .file("src/window_shim.m")
        .file("src/picker.m")
        .file("src/between.m")
        .flag("-fobjc-arc")
        .compile("sr_window_shim");
    for framework in [
        "Carbon",
        "Cocoa",
        "QuartzCore",
        "CoreVideo",
        "IOSurface",
        "CoreGraphics",
        "Metal",
        "Network",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
