use std::{env, fmt::Write, fs, path::PathBuf};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return;
    }
    let hook_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../fod/aod_hook");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    for source in ["libnees_aod_hook.cpp", "handler_dex.h", "nees_aod_inject_embedded.cpp"] {
        println!("cargo:rerun-if-changed={}", hook_dir.join(source).display());
    }

    // Build the hook before embedding it, so source edits cannot silently ship
    // the stale checked-in shared object or depend on an untracked archive.
    let mut build = cc::Build::new();
    build.cpp(true).std("c++17");
    let mut command = build.get_compiler().to_command();
    let status = command
        .args(["-shared", "-fPIC", "-O2", "-static-libstdc++"])
        .arg(hook_dir.join("libnees_aod_hook.cpp"))
        .args(["-llog", "-ldl", "-o"])
        .arg(out.join("libnees_aod_hook.so"))
        .status()
        .expect("run Android C++ compiler for SystemUI hook");
    assert!(status.success(), "SystemUI hook compilation failed");
    let bytes = fs::read(out.join("libnees_aod_hook.so")).unwrap();
    let mut header = String::from("#include <stddef.h>\nstatic const unsigned char EMBEDDED_HOOK_SO[] = {\n");
    for chunk in bytes.chunks(16) {
        for byte in chunk {
            write!(header, "0x{byte:02x},").unwrap();
        }
        header.push('\n');
    }
    header.push_str("};\nstatic const size_t EMBEDDED_HOOK_SO_LEN = sizeof(EMBEDDED_HOOK_SO);\n");
    fs::write(out.join("embedded_hook_so.h"), header).unwrap();
    build
        .include(&out)
        .file(hook_dir.join("nees_aod_inject_embedded.cpp"))
        .compile("nees_inject");
    println!("cargo:rustc-link-lib=log");
    println!("cargo:rustc-link-lib=dl");
}
