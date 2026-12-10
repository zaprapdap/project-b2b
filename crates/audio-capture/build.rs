// SPDX-License-Identifier: GPL-3.0-or-later
use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=csrc/coreaudio_capture_shim.c");
    println!("cargo:rerun-if-changed=csrc/wasapi_capture_shim.c");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));

    if target_os == "macos" {
        let obj = out_dir.join("coreaudio_capture_shim.o");
        let lib = out_dir.join("libb2b_ca_capture.a");
        let cc = env::var("CC").unwrap_or_else(|_| "cc".to_string());
        let status = Command::new(&cc)
            .args([
                "-c",
                "-O2",
                "-fPIC",
                "-Wall",
                "-Wextra",
                "-std=c11",
                "csrc/coreaudio_capture_shim.c",
                "-o",
            ])
            .arg(&obj)
            .status()
            .expect("invoke cc for macOS Core Audio capture shim");
        assert!(status.success(), "failed to compile coreaudio_capture_shim.c");

        let ar = Command::new("ar")
            .args(["rcs"])
            .arg(&lib)
            .arg(&obj)
            .status()
            .expect("invoke ar for macOS Core Audio capture shim");
        assert!(ar.success(), "failed to archive libb2b_ca_capture.a");

        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=b2b_ca_capture");
        println!("cargo:rustc-link-lib=framework=CoreAudio");
        println!("cargo:rustc-link-lib=framework=AudioToolbox");
        println!("cargo:rustc-link-lib=framework=AudioUnit");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
    } else if target_os == "windows" {
        let obj = out_dir.join("wasapi_capture_shim.obj");
        let lib = out_dir.join("b2b_wasapi_capture.lib");
        let cc = env::var("CC").unwrap_or_else(|_| "cl".to_string());
        let status = Command::new(&cc)
            .args([
                "/nologo",
                "/c",
                "/O2",
                "/W3",
                "/std:c11",
                "csrc/wasapi_capture_shim.c",
                &format!("/Fo{}", obj.display()),
            ])
            .status()
            .expect("invoke cl.exe for Windows WASAPI capture shim");
        assert!(status.success(), "failed to compile wasapi_capture_shim.c");

        let ar = Command::new("lib")
            .arg("/NOLOGO")
            .arg(format!("/OUT:{}", lib.display()))
            .arg(&obj)
            .status()
            .expect("invoke lib.exe for Windows WASAPI capture shim");
        assert!(ar.success(), "failed to archive b2b_wasapi_capture.lib");

        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=b2b_wasapi_capture");
        println!("cargo:rustc-link-lib=ole32");
        println!("cargo:rustc-link-lib=avrt");
        println!("cargo:rustc-link-lib=uuid");
    }
}
