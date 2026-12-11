fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=src/macos.m");
        cc::Build::new()
            .file("src/macos.m")
            .flag("-fobjc-arc")
            .compile("overlay");
        println!("cargo:rustc-link-lib=framework=AppKit");
        println!("cargo:rustc-link-lib=framework=Carbon");
    }
}
