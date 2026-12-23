fn main() {
    // Fluent (Windows 11) style for the built-in controls, dark.
    slint_build::compile_with_config("ui/app.slint", slint_build::CompilerConfiguration::new().with_style("fluent-dark".into()))
        .expect("the interface file has an error");

    // Windows: embed the manifest, which asks for administrator rights at start (the sensor
    // driver needs them) and turns on per-monitor DPI.
    let target = std::env::var("TARGET").unwrap_or_default();
    if target.contains("windows") && target.contains("msvc") {
        let manifest = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("gamekit.manifest");
        println!("cargo:rerun-if-changed=gamekit.manifest");
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", manifest.display());
        println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:NO");
        // The program's icon.
        println!("cargo:rerun-if-changed=gamekit.rc");
        println!("cargo:rerun-if-changed=res/icon/gamekit.ico");
        if let Some(res) = compile_rc("gamekit.rc") {
            println!("cargo:rustc-link-arg-bins={}", res.display());
        }
    }
}

/// Compiles a resource script with the Windows SDK's rc.exe (the newest one installed) and returns the .res file.
fn compile_rc(script: &str) -> Option<std::path::PathBuf> {
    let out = std::path::Path::new(&std::env::var("OUT_DIR").ok()?).join("gamekit.res");
    let kits = std::path::Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut versions: Vec<std::path::PathBuf> = std::fs::read_dir(kits).ok()?.flatten().map(|e| e.path()).filter(|p| p.join(r"x64\rc.exe").exists()).collect();
    versions.sort();
    let rc = versions.last()?.join(r"x64\rc.exe");
    let ok = std::process::Command::new(rc).args(["/nologo", "/fo"]).arg(&out).arg(script).status().ok()?.success();
    if !ok {
        println!("cargo:warning=the program icon could not be added (rc.exe failed)");
        return None;
    }
    Some(out)
}
