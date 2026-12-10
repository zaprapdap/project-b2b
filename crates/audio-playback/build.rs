// SPDX-License-Identifier: GPL-3.0-or-later
use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=csrc/coreaudio_playback_shim.c");
    println!("cargo:rerun-if-changed=csrc/wasapi_playback_shim.c");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));

    if target_os == "macos" {
        let obj = out_dir.join("coreaudio_playback_shim.o");
        let lib = out_dir.join("libb2b_ca_playback.a");
        let cc = env::var("CC").unwrap_or_else(|_| "cc".to_string());
        let status = Command::new(&cc)
            .args([
                "-c",
                "-O2",
                "-fPIC",
                "-Wall",
                "-Wextra",
                "-std=c11",
                "csrc/coreaudio_playback_shim.c",
                "-o",
            ])
            .arg(&obj)
            .status()
            .expect("invoke cc for macOS Core Audio playback shim");
        assert!(
            status.success(),
            "failed to compile coreaudio_playback_shim.c"
        );

        let ar = Command::new("ar")
            .args(["rcs"])
            .arg(&lib)
            .arg(&obj)
            .status()
            .expect("invoke ar for macOS Core Audio playback shim");
        assert!(ar.success(), "failed to archive libb2b_ca_playback.a");

        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=b2b_ca_playback");
        println!("cargo:rustc-link-lib=framework=CoreAudio");
        println!("cargo:rustc-link-lib=framework=AudioToolbox");
        println!("cargo:rustc-link-lib=framework=AudioUnit");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
    } else if target_os == "windows" {
        let obj = out_dir.join("wasapi_playback_shim.obj");
        let lib = out_dir.join("b2b_wasapi_playback.lib");
        let cc = env::var("CC").unwrap_or_else(|_| "cl".to_string());
        let status = Command::new(&cc)
            .args([
                "/nologo",
                "/c",
                "/O2",
                "/W3",
                "/std:c11",
                "csrc/wasapi_playback_shim.c",
                &format!("/Fo{}", obj.display()),
            ])
            .status()
            .expect("invoke cl.exe for Windows WASAPI playback shim");
        assert!(
            status.success(),
            "failed to compile wasapi_playback_shim.c"
        );

        let ar = Command::new("lib")
            .arg("/NOLOGO")
            .arg(format!("/OUT:{}", lib.display()))
            .arg(&obj)
            .status()
            .expect("invoke lib.exe for Windows WASAPI playback shim");
        assert!(ar.success(), "failed to archive b2b_wasapi_playback.lib");

        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=b2b_wasapi_playback");
        println!("cargo:rustc-link-lib=ole32");
        println!("cargo:rustc-link-lib=avrt");
        println!("cargo:rustc-link-lib=uuid");
    }
}
