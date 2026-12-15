use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Inject the build version (commit hash) into FileVersion/ProductVersion without
/// modifying the tracked NoneIME.rc file.
fn inject_version(rc_content: &str, version: &str) -> String {
    let version: String = version
        .trim()
        .chars()
        .filter(|c| !c.is_control() && *c != '"')
        .collect();
    if version.is_empty() {
        return rc_content.to_string();
    }

    let mut output = String::with_capacity(rc_content.len());
    for line in rc_content.lines() {
        let trimmed = line.trim_start();
        let key = if trimmed.starts_with("VALUE \"FileVersion\"") {
            Some("FileVersion")
        } else if trimmed.starts_with("VALUE \"ProductVersion\"") {
            Some("ProductVersion")
        } else {
            None
        };

        match key {
            Some(key) => {
                let indent = &line[..line.len() - trimmed.len()];
                output.push_str(&format!("{indent}VALUE \"{key}\", \"{version}\"\n"));
            }
            None => {
                output.push_str(line);
                output.push('\n');
            }
        }
    }
    output
}

fn resolve_version(manifest_dir: &str) -> Option<String> {
    if let Ok(version) = env::var("NONEIME_VERSION") {
        let version = version.trim().to_string();
        if !version.is_empty() {
            return Some(version);
        }
    }

    let output = Command::new("git")
        .args(["rev-parse", "--short=7", "HEAD"])
        .current_dir(manifest_dir)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if version.is_empty() {
        None
    } else {
        Some(version)
    }
}

fn main() {
    println!("cargo:rerun-if-changed=NoneIME.rc");
    println!("cargo:rerun-if-changed=NoneIME.def");
    println!("cargo:rerun-if-changed=include/resource.h");
    println!("cargo:rerun-if-changed=image/NoneIME.ico");
    println!("cargo:rerun-if-changed=image/ImeModeOn.ico");
    println!("cargo:rerun-if-changed=image/ImeModeOff.ico");
    println!("cargo:rerun-if-changed=Dictionary/boshiamy.bin");
    println!("cargo:rerun-if-env-changed=NONEIME_VERSION");
    if Path::new(".git/HEAD").exists() {
        println!("cargo:rerun-if-changed=.git/HEAD");
    }

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let manifest_dir = env::var("CARGO_MANIFEST_DIR").unwrap();
    let out_dir = env::var("OUT_DIR").unwrap();
    let rc_path = Path::new(&manifest_dir).join("NoneIME.rc");

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    // Pass .def file with appropriate linker flag
    let def_path = Path::new(&manifest_dir).join("NoneIME.def");
    if target_env == "msvc" {
        println!("cargo:rustc-cdylib-link-arg=/DEF:{}", def_path.display());
    } else {
        println!("cargo:rustc-cdylib-link-arg={}", def_path.display());
    }

    // Prepare a normalized .rc file (generated in OUT_DIR, never in the source tree)
    // with the build version injected and forward slashes for cross-compilers.
    let rc_content = fs::read_to_string(&rc_path).unwrap();
    let version = resolve_version(&manifest_dir)
        .unwrap_or_else(|| "1.0.0.0".to_string());
    let rc_with_version = inject_version(&rc_content, &version);
    let normalized_rc = rc_with_version.replace('\\', "/");
    let normalized_rc_path = PathBuf::from(&out_dir).join("NoneIME_normalized.rc");
    fs::write(&normalized_rc_path, &normalized_rc).unwrap();

    if target_env == "gnu" {
        let windres_cmd = match target_arch.as_str() {
            "x86" => "i686-w64-mingw32-windres",
            _ => "x86_64-w64-mingw32-windres",
        };
        // Verify windres tool existence
        if Command::new(windres_cmd).arg("--version").output().is_ok() {
            let out_obj = Path::new(&out_dir).join("NoneIME_res.o");
            let status = Command::new(windres_cmd)
                .current_dir(&manifest_dir)
                .args([
                    "-i",
                    normalized_rc_path.to_str().unwrap(),
                    "-o",
                    out_obj.to_str().unwrap(),
                    "-I",
                    &manifest_dir,
                ])
                .status();

            if let Ok(st) = status {
                if st.success() {
                    println!("cargo:rustc-link-arg={}", out_obj.display());
                    return;
                }
            }
        }
    }

    // For MSVC (or when windres is not used), compile using embed-resource.
    // Link explicitly into the cdylib (NoneIME.dll): `compile` only links into binary
    // targets when the crate also defines a [[bin]].
    let _ = embed_resource::compile_for_cdylib(&normalized_rc_path, &[&manifest_dir]);
}
