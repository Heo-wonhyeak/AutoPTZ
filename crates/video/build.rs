use std::{env, path::PathBuf, process::Command};

fn run(command: &mut Command) {
    assert!(
        command.status().expect("start Apple toolchain").success(),
        "{command:?}"
    );
}

fn main() {
    let target = env::var("TARGET").unwrap();
    assert!(
        target.ends_with("apple-darwin"),
        "autoptz-video requires macOS"
    );
    let arch = if target.starts_with("aarch64") {
        "arm64"
    } else {
        "x86_64"
    };
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let mut objects = Vec::new();
    for source in ["capture", "vision"] {
        let path = format!("native/{source}.m");
        println!("cargo:rerun-if-changed={path}");
        let obj = out.join(format!("{source}.o"));
        run(Command::new("xcrun")
            .args([
                "--sdk",
                "macosx",
                "clang",
                "-arch",
                arch,
                "-mmacosx-version-min=12.0",
                "-fobjc-arc",
                "-fblocks",
                "-O2",
                "-Wall",
                "-Werror",
                "-c",
                &path,
                "-o",
            ])
            .arg(&obj));
        objects.push(obj);
    }
    println!("cargo:rerun-if-changed=native/video.h");
    run(Command::new("xcrun")
        .args(["ar", "rcs"])
        .arg(out.join("libautoptz_apple.a"))
        .args(objects));
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=autoptz_apple");
    for framework in [
        "Foundation",
        "AVFoundation",
        "CoreMedia",
        "CoreMediaIO",
        "CoreVideo",
        "Vision",
        "ImageIO",
        "CoreGraphics",
        "CoreFoundation",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
