fn main() {
    println!("cargo:rerun-if-env-changed=AOLA_ICON_RES");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        if let Ok(path) = std::env::var("AOLA_ICON_RES") {
            println!("cargo:rerun-if-changed={path}");
            println!("cargo:rustc-link-arg={path}");
        }
    }
}
