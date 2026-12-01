fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        let hook_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../fod/aod_hook");
        println!("cargo:rustc-link-search=native={}", hook_dir.display());
        println!("cargo:rustc-link-lib=static=nees_inject");
        println!("cargo:rerun-if-changed={}", hook_dir.join("libnees_inject.a").display());
        println!("cargo:rustc-link-lib=log");
        println!("cargo:rustc-link-lib=dl");
    }
}
