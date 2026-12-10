// SPDX-License-Identifier: GPL-3.0-or-later
use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=csrc/openssl_dtls_shim.c");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let obj_path = out_dir.join("openssl_dtls_shim.o");
    let lib_path = out_dir.join("libb2b_openssl_shim.a");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();

    if target_os == "windows" {
        // MSVC / clang-cl support when building on Windows with OpenSSL (vcpkg / OPENSSL_DIR)
        let cc = env::var("CC").unwrap_or_else(|_| "cl".to_string());
        let mut cmd = Command::new(&cc);
        if let Ok(openssl_dir) = env::var("OPENSSL_DIR") {
            cmd.arg(format!("/I{}\\include", openssl_dir));
            println!("cargo:rustc-link-search=native={}\\lib", openssl_dir);
        }
        let status = cmd
            .args([
                "/c",
                "/O2",
                "/W3",
                "csrc/openssl_dtls_shim.c",
                &format!("/Fo{}", obj_path.display()),
            ])
            .status()
            .expect("failed to invoke C compiler on Windows");
        assert!(status.success(), "failed to compile openssl_dtls_shim.c");

        let lib_status = Command::new("lib")
            .arg(format!("/OUT:{}", out_dir.join("b2b_openssl_shim.lib").display()))
            .arg(&obj_path)
            .status()
            .expect("failed to invoke lib.exe");
        assert!(lib_status.success(), "failed to archive b2b_openssl_shim.lib");

        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=b2b_openssl_shim");
        println!("cargo:rustc-link-lib=libssl");
        println!("cargo:rustc-link-lib=libcrypto");
        return;
    }

    let cc = env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let mut cmd = Command::new(&cc);
    cmd.args(["-c", "-O2", "-fPIC", "-Wall", "-Wextra", "-std=c11"]);

    if target_os == "macos" {
        // Support Homebrew OpenSSL 3 on Apple Silicon and Intel macOS
        for prefix in ["/opt/homebrew/opt/openssl@3", "/usr/local/opt/openssl@3"] {
            if std::path::Path::new(prefix).exists() {
                cmd.arg(format!("-I{}/include", prefix));
                println!("cargo:rustc-link-search=native={}/lib", prefix);
                break;
            }
        }
    }
    if let Ok(openssl_dir) = env::var("OPENSSL_DIR") {
        cmd.arg(format!("-I{}/include", openssl_dir));
        println!("cargo:rustc-link-search=native={}/lib", openssl_dir);
        println!("cargo:rustc-link-search=native={}/lib64", openssl_dir);
    }

    let status = cmd
        .args(["csrc/openssl_dtls_shim.c", "-o"])
        .arg(&obj_path)
        .status()
        .expect("failed to invoke C compiler");
    assert!(status.success(), "failed to compile openssl_dtls_shim.c");

    let ar_status = Command::new("ar")
        .args(["rcs"])
        .arg(&lib_path)
        .arg(&obj_path)
        .status()
        .expect("failed to invoke ar");
    assert!(ar_status.success(), "failed to archive libb2b_openssl_shim.a");

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=b2b_openssl_shim");
    println!("cargo:rustc-link-lib=ssl");
    println!("cargo:rustc-link-lib=crypto");
}
