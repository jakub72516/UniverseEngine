use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn run(command: &mut Command, label: &str) {
    let output = command
        .output()
        .unwrap_or_else(|e| panic!("failed to spawn {label}: {e}"));
    if !output.status.success() {
        eprintln!("--- {label} stdout ---");
        eprintln!("{}", String::from_utf8_lossy(&output.stdout));
        eprintln!("--- {label} stderr ---");
        eprintln!("{}", String::from_utf8_lossy(&output.stderr));
        panic!("{label} failed with {}", output.status);
    }
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let engine_dir = manifest_dir.join("..").join("..").join("engine");
    if !engine_dir.exists() {
        panic!("engine directory not found at {}", engine_dir.display());
    }
    for path in collect_files(&engine_dir.join("src")) {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    for path in collect_files(&engine_dir.join("include")) {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    println!(
        "cargo:rerun-if-changed={}",
        engine_dir.join("CMakeLists.txt").display()
    );
    println!("cargo:rerun-if-env-changed=UE_ENGINE_LIB_DIR");
    println!("cargo:rerun-if-env-changed=UE_ENGINE_SKIP_BUILD");

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();

    let lib = if let Ok(dir) = env::var("UE_ENGINE_LIB_DIR") {
        println!("cargo:rustc-link-search=native={dir}");
        None
    } else {
        let build_dir = out_dir.join("ue-engine-build");
        if env::var("UE_ENGINE_SKIP_BUILD").as_deref() != Ok("1") {
            let mut configure = Command::new("cmake");
            configure
                .arg("-S")
                .arg(&engine_dir)
                .arg("-B")
                .arg(&build_dir)
                .arg("-DCMAKE_BUILD_TYPE=Release")
                .arg("-DUE_BUILD_TESTS=OFF")
                .arg("-DUE_BUILD_BENCH=OFF");
            if target_os == "windows" {
                configure.arg("-A").arg("x64");
            }
            run(&mut configure, "cmake configure");

            let mut build = Command::new("cmake");
            build
                .arg("--build")
                .arg(&build_dir)
                .arg("--config")
                .arg("Release")
                .arg("--parallel");
            run(&mut build, "cmake build");
        }
        Some(find_library(&build_dir, &target_os))
    };

    if let Some(path) = lib {
        let dir = path.parent().expect("library path has no parent");
        println!("cargo:rustc-link-search=native={}", dir.display());
        println!("cargo:rustc-link-lib=static=ue_engine");
    } else {
        println!("cargo:rustc-link-lib=static=ue_engine");
    }

    if target_env == "msvc" {
        // C++ standard library runtime; MSVC object files carry defaultlib
        // directives, but naming it explicitly makes the dependency clear.
        println!("cargo:rustc-link-lib=msvcprt");
    } else if target_env == "gnu" {
        println!("cargo:rustc-link-lib=stdc++");
        println!("cargo:rustc-link-lib=m");
    } else if target_env == "musl" {
        println!("cargo:rustc-link-lib=stdc++");
        println!("cargo:rustc-link-lib=m");
    }
}

fn find_library(build_dir: &Path, target_os: &str) -> PathBuf {
    let candidates: &[&str] = if target_os == "windows" {
        &["Release/ue_engine.lib", "ue_engine.lib", "lib/ue_engine.lib"]
    } else {
        &[
            "Release/libue_engine.a",
            "libue_engine.a",
            "lib/libue_engine.a",
        ]
    };
    for candidate in candidates {
        let path = build_dir.join(candidate);
        if path.exists() {
            return path;
        }
    }
    panic!(
        "built ue_engine library not found under {}",
        build_dir.display()
    );
}

fn collect_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(collect_files(&path));
        } else {
            out.push(path);
        }
    }
    out
}
