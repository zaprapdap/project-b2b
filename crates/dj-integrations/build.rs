// SPDX-License-Identifier: GPL-3.0-or-later
use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=csrc/b2b_ableton_link_shim.cpp");
    println!("cargo:rerun-if-changed=build.rs");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let link_root = manifest_dir.join("..").join("..").join("third_party").join("ableton-link");
    let link_inc = link_root.join("include");
    // Point directly to modules/asio-standalone/include (avoiding Windows symlink issues on asio/include)
    let asio_inc = link_root.join("modules").join("asio-standalone").join("include");

    assert!(
        link_inc.join("ableton").join("Link.hpp").exists(),
        "Ableton Link headers missing at {}. Run: git submodule update --init --recursive",
        link_inc.display()
    );
    assert!(
        asio_inc.join("asio").join("version.hpp").exists(),
        "Asio Standalone headers missing at {}. Run: git submodule update --init --recursive",
        asio_inc.display()
    );

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));

    if target_os == "windows" {
        let obj = out_dir.join("b2b_ableton_link_shim.obj");
        let lib = out_dir.join("b2b_ableton_link.lib");
        let cxx = env::var("CXX").unwrap_or_else(|_| "cl".to_string());
        let target_features = env::var("CARGO_CFG_TARGET_FEATURE").unwrap_or_default();
        let crt_flag = if target_features.split(',').any(|f| f == "crt-static") {
            "/MT"
        } else {
            "/MD"
        };

        let status = Command::new(&cxx)
            .args([
                "/nologo",
                "/c",
                "/O2",
                "/W3",
                "/EHsc",
                "/std:c++17",
                crt_flag,
                "/DLINK_PLATFORM_WINDOWS=1",
                "/DINCL_EXTRA_HTON_FUNCTIONS=1",
                "/D_WIN32_WINNT=0x0601",
                "/DASIO_STANDALONE=1",
                "/DASIO_NO_TYPEID=1",
                "/DASIO_VERSION_NAMESPACE=b2b_link_asio",
                "/DNOMINMAX",
                "/DWIN32_LEAN_AND_MEAN",
            ])
            .arg("/I")
            .arg(&link_inc)
            .arg("/I")
            .arg(&asio_inc)
            .arg("csrc/b2b_ableton_link_shim.cpp")
            .arg(format!("/Fo{}", obj.display()))
            .status()
            .expect("failed to invoke C++ compiler (cl.exe) for Ableton Link shim");
        assert!(status.success(), "failed to compile b2b_ableton_link_shim.cpp on Windows");

        let ar = Command::new("lib")
            .arg("/NOLOGO")
            .arg(format!("/OUT:{}", lib.display()))
            .arg(&obj)
            .status()
            .expect("failed to invoke lib.exe for b2b_ableton_link.lib");
        assert!(ar.success(), "failed to archive b2b_ableton_link.lib");

        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=b2b_ableton_link");
        println!("cargo:rustc-link-lib=ws2_32");
        println!("cargo:rustc-link-lib=iphlpapi");
        println!("cargo:rustc-link-lib=winmm");
        return;
    }

    let obj = out_dir.join("b2b_ableton_link_shim.o");
    let lib = out_dir.join("libb2b_ableton_link.a");
    let cxx = env::var("CXX").unwrap_or_else(|_| "c++".to_string());
    let mut cmd = Command::new(&cxx);
    cmd.args([
        "-c",
        "-O2",
        "-fPIC",
        "-std=c++17",
        "-DLINK_PLATFORM_UNIX=1",
        "-DASIO_STANDALONE=1",
        "-DASIO_NO_TYPEID=1",
        "-DASIO_VERSION_NAMESPACE=b2b_link_asio",
    ]);

    if target_os == "macos" {
        let deploy_target = env::var("MACOSX_DEPLOYMENT_TARGET")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "12.0".to_string());
        cmd.arg("-DLINK_PLATFORM_MACOSX=1")
            .arg(format!("-mmacosx-version-min={}", deploy_target));
        let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
        match target_arch.as_str() {
            "aarch64" => {
                cmd.args(["-arch", "arm64"]);
            }
            "x86_64" => {
                cmd.args(["-arch", "x86_64"]);
            }
            _ => {}
        }
    } else {
        cmd.arg("-DLINK_PLATFORM_LINUX=1");
    }

    cmd.arg("-I")
        .arg(&link_inc)
        .arg("-isystem")
        .arg(&asio_inc)
        .arg("csrc/b2b_ableton_link_shim.cpp")
        .arg("-o")
        .arg(&obj);

    let status = cmd
        .status()
        .expect("failed to invoke C++17 compiler for Ableton Link shim");
    assert!(status.success(), "failed to compile b2b_ableton_link_shim.cpp");

    let ar = Command::new("ar")
        .args(["rcs"])
        .arg(&lib)
        .arg(&obj)
        .status()
        .expect("failed to invoke ar for libb2b_ableton_link.a");
    assert!(ar.success(), "failed to archive libb2b_ableton_link.a");

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=b2b_ableton_link");
    if target_os == "macos" {
        println!("cargo:rustc-link-lib=dylib=c++");
    } else {
        println!("cargo:rustc-link-lib=dylib=stdc++");
        println!("cargo:rustc-link-lib=dylib=pthread");
        println!("cargo:rustc-link-lib=dylib=atomic");
    }
}
