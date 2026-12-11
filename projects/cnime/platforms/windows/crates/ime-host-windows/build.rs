fn main() {
    if std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default() != "msvc" {
        return;
    }

    let manifest_dir = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo always sets CARGO_MANIFEST_DIR"),
    );
    let resource_script = manifest_dir.join("resources/ime-host-windows.rc");
    let dpi_manifest = manifest_dir.join("resources/per-monitor-v2.manifest");
    let icon_directory = manifest_dir.join("../ime-tip-windows/resources/icons");
    let output_directory =
        std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo always sets OUT_DIR"));
    let compiled_resources = output_directory.join("ime-host-windows.res");
    let resource_compiler = find_resource_compiler()
        .expect("Windows SDK rc.exe is required to embed the status-bar icon suite");
    let status = std::process::Command::new(resource_compiler)
        .current_dir(&manifest_dir)
        .arg("/nologo")
        .arg("/fo")
        .arg(&compiled_resources)
        .arg(&resource_script)
        .status()
        .expect("failed to run Windows SDK rc.exe");
    assert!(
        status.success(),
        "Windows status-bar resource compilation failed"
    );

    println!("cargo::rerun-if-changed={}", resource_script.display());
    println!("cargo::rerun-if-changed={}", dpi_manifest.display());
    for icon in ["app.ico", "mode-chinese.ico", "mode-direct.ico"] {
        println!(
            "cargo::rerun-if-changed={}",
            icon_directory.join(icon).display()
        );
    }
    println!(
        "cargo::rustc-link-arg-bin=ime-host-windows={}",
        compiled_resources.display()
    );
    println!(
        "cargo::rustc-link-arg-bin=cnime-status-bar-preview={}",
        compiled_resources.display()
    );
    println!(
        "cargo::rustc-link-arg-bin=cnime-settings-preview={}",
        compiled_resources.display()
    );
    println!(
        "cargo::rustc-link-arg-bin=cnime-settings={}",
        compiled_resources.display()
    );
}

fn find_resource_compiler() -> Option<std::path::PathBuf> {
    if let Some(explicit) = std::env::var_os("RC") {
        let explicit = std::path::PathBuf::from(explicit);
        if explicit.is_file() {
            return Some(explicit);
        }
    }
    let program_files = std::env::var_os("ProgramFiles(x86)")?;
    let bin = std::path::PathBuf::from(program_files).join("Windows Kits/10/bin");
    let mut versions = std::fs::read_dir(bin)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect::<Vec<_>>();
    versions.sort_by(|left, right| right.file_name().cmp(&left.file_name()));
    for version in versions {
        for architecture in ["x64", "x86"] {
            let candidate = version.join(architecture).join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}
