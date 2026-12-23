//! `ghostdesk-media` build script: on macOS compiles the Objective-C ScreenCaptureKit and Metal
//! area-average downscale bridge and links the system frameworks; on Intel and AMD it makes a missing
//! `nasm` visible.
//!
//! @author kongweiguang

use std::{env, process::Command};

/// Build entry: registers change tracking for the bridge sources, and only for macOS targets
/// compiles the `.m` bridge sources and emits framework link directives.
fn main() {
    println!("cargo:rerun-if-changed=src/capture/mac_sck_bridge_common.h");
    println!("cargo:rerun-if-changed=src/capture/mac_sck_display.m");
    println!("cargo:rerun-if-changed=src/capture/mac_sck_bridge.m");
    println!("cargo:rerun-if-changed=src/capture/mac_sck_metal_scale.m");
    compile_macos_bridge_if_needed();
    require_nasm();
}

/// `openh264-sys2` silently leaves out its assembly code when `nasm` is missing. Encoding a 1080p
/// frame then takes about 56 ms instead of 16 ms, so remote sessions stay below 20 frames per second.
fn require_nasm() {
    println!("cargo:rerun-if-env-changed=OPENH264_NO_ASM");
    println!("cargo:rerun-if-env-changed=NASM");
    println!("cargo:rerun-if-env-changed=PATH");
    let is_x86 = env::var("CARGO_CFG_TARGET_ARCH").is_ok_and(|arch| arch.starts_with("x86"));
    let software_codec = env::var_os("CARGO_FEATURE_DESKTOP").is_some();
    if !is_x86 || !software_codec || env::var_os("OPENH264_NO_ASM").is_some() {
        return;
    }
    let nasm = env::var_os("NASM").unwrap_or_else(|| "nasm".into());
    if Command::new(nasm).arg("-v").output().is_ok() {
        return;
    }
    let message = "nasm is not installed, so software video would be about 3 times slower. \
Install it, run `cargo clean --release -p openh264-sys2` and build again";
    if env::var("PROFILE").is_ok_and(|profile| profile == "release") {
        eprintln!("{message}. Set OPENH264_NO_ASM=1 to build without it.");
        std::process::exit(1);
    }
    println!("cargo:warning={message}");
}

/// When the `desktop` feature is enabled and the target is macOS, compiles the Objective-C + Metal
/// bridge with `cc` in ARC mode and declares the system framework links.
#[cfg(target_os = "macos")]
fn compile_macos_bridge_if_needed() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos")
        || std::env::var_os("CARGO_FEATURE_DESKTOP").is_none()
    {
        return;
    }
    cc::Build::new()
        .include("src/capture")
        .file("src/capture/mac_sck_display.m")
        .file("src/capture/mac_sck_bridge.m")
        .file("src/capture/mac_sck_metal_scale.m")
        .flag("-fobjc-arc")
        .compile("ghostdesk_mac_sck_bridge");

    for framework in [
        "AppKit",
        "ScreenCaptureKit",
        "CoreGraphics",
        "CoreMedia",
        "CoreVideo",
        "CoreFoundation",
        "Foundation",
        "Metal",
        "VideoToolbox",
        "CoreAudio",
        "AudioToolbox",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}

/// Non-macOS hosts need not compile the Objective-C bridge, keeping Windows / Linux builds free of
/// side effects.
#[cfg(not(target_os = "macos"))]
fn compile_macos_bridge_if_needed() {}
