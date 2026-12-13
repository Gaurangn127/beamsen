use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=assets/beamsen.ico");
    println!("cargo:rerun-if-changed=assets/beamsen.rc");
    if env::var("CARGO_CFG_TARGET_OS").unwrap() != "windows" {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let (mut cmd, resource) = if env::var("CARGO_CFG_TARGET_ENV").unwrap() == "msvc" {
        let resource = out.join("beamsen.res");
        let mut cmd = Command::new("rc.exe");
        // Cargo can run outside a Visual Studio developer shell.
        #[cfg(windows)]
        if let Some(cl) = cc::windows_registry::find_tool(&env::var("TARGET").unwrap(), "cl.exe") {
            cmd.envs(cl.get_envs());
        }
        cmd.args(["/nologo", "/fo"])
            .arg(&resource)
            .arg("assets/beamsen.rc");
        (cmd, resource)
    } else {
        let resource = out.join("beamsen.o");
        let mut cmd = Command::new(env::var_os("WINDRES").unwrap_or_else(|| "windres".into()));
        cmd.args(["-i", "assets/beamsen.rc", "-O", "coff", "-o"])
            .arg(&resource);
        (cmd, resource)
    };
    assert!(cmd.status().expect("Windows resource compiler").success());
    println!("cargo:rustc-link-arg-bin=beamsen={}", resource.display());
}
