fn main() {
    println!("cargo:rerun-if-changed=macos/Operator.m");
    println!("cargo:rerun-if-changed=macos/Operator.h");
    for path in ["macos/Controls.h", "macos/Preview.m", "macos/DevicePanel.m"] {
        println!("cargo:rerun-if-changed={path}");
    }
    let mut build = cc::Build::new();
    if std::env::var_os("CARGO_FEATURE_BLE_FIXTURE").is_some() {
        build.define("AUTOPTZ_BLE_FIXTURE", None);
    }
    build
        .files(["macos/Operator.m", "macos/Preview.m", "macos/DevicePanel.m"])
        .flag("-fobjc-arc")
        .flag("-fblocks")
        .flag("-mmacosx-version-min=12.0")
        .compile("operator");
    for framework in ["AppKit", "Foundation", "CoreGraphics", "QuartzCore"] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
