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
        // MSVC / clang-cl support when building on Windows with OpenSSL (Shining Light / choco / vcpkg)
        let win_obj = out_dir.join("openssl_dtls_shim.obj");
        let cc = env::var("CC").unwrap_or_else(|_| "cl".to_string());
        let mut cmd = Command::new(&cc);

        let mut search_roots: Vec<PathBuf> = Vec::new();
        if let Ok(openssl_dir) = env::var("OPENSSL_DIR") {
            if !openssl_dir.trim().is_empty() {
                search_roots.push(PathBuf::from(openssl_dir));
            }
        }
        for fallback in [
            "C:\\Program Files\\OpenSSL-Win64",
            "C:\\Program Files\\OpenSSL",
            "C:\\OpenSSL-Win64",
        ] {
            search_roots.push(PathBuf::from(fallback));
        }

        let mut found_inc: Option<PathBuf> = None;
        let mut found_lib: Option<PathBuf> = None;
        for root in &search_roots {
            let inc = root.join("include");
            if found_inc.is_none() && inc.join("openssl").join("ssl.h").exists() {
                found_inc = Some(inc);
            }
            if found_lib.is_none() {
                for sub in ["lib\\VC\\x64\\MD", "lib", "lib\\VC\\x64\\MT", "lib\\VC"] {
                    let cand = root.join(sub);
                    if cand.join("libssl.lib").exists() && cand.join("libcrypto.lib").exists() {
                        found_lib = Some(cand);
                        break;
                    }
                }
            }
        }

        let inc_dir = found_inc.unwrap_or_else(|| {
            panic!(
                "OpenSSL headers (include\\openssl\\ssl.h) not found in {:?}",
                search_roots
            )
        });
        let lib_dir = found_lib.unwrap_or_else(|| {
            panic!(
                "OpenSSL MSVC libraries (libssl.lib + libcrypto.lib) not found in {:?}",
                search_roots
            )
        });

        cmd.arg("/I").arg(&inc_dir);
        println!("cargo:rustc-link-search=native={}", lib_dir.display());

        let status = cmd
            .args([
                "/nologo",
                "/c",
                "/O2",
                "/W3",
                "/std:c11",
                "csrc/openssl_dtls_shim.c",
                &format!("/Fo{}", win_obj.display()),
            ])
            .status()
            .expect("failed to invoke C compiler on Windows");
        assert!(status.success(), "failed to compile openssl_dtls_shim.c");

        let lib_status = Command::new("lib")
            .arg("/NOLOGO")
            .arg(format!("/OUT:{}", out_dir.join("b2b_openssl_shim.lib").display()))
            .arg(&win_obj)
            .status()
            .expect("failed to invoke lib.exe");
        assert!(lib_status.success(), "failed to archive b2b_openssl_shim.lib");

        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=b2b_openssl_shim");
        println!("cargo:rustc-link-lib=libssl");
        println!("cargo:rustc-link-lib=libcrypto");
        println!("cargo:rustc-link-lib=crypt32");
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
        let trimmed = openssl_dir.trim();
        if !trimmed.is_empty() {
            cmd.arg(format!("-I{}/include", trimmed));
            println!("cargo:rustc-link-search=native={}/lib", trimmed);
            println!("cargo:rustc-link-search=native={}/lib64", trimmed);
        }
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
