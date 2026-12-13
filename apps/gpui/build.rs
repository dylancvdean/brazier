use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rustc-check-cfg=cfg(voice_enabled)");
    println!("cargo:rerun-if-env-changed=BRAZIER_ENABLE_VOICE");
    if env::var("BRAZIER_ENABLE_VOICE").as_deref() == Ok("1") {
        println!("cargo:rustc-cfg=voice_enabled");
    }
    // Only bundle.sh opts into the AppKit bridges. Plain cargo builds need no Swift toolchain.
    println!("cargo:rustc-check-cfg=cfg(sparkle)");
    println!("cargo:rustc-check-cfg=cfg(mac_bundle)");
    println!("cargo:rerun-if-env-changed=BRAZIER_MAC_BUNDLE");
    println!("cargo:rerun-if-env-changed=BRAZIER_SPARKLE_DIR");
    if env::var_os("BRAZIER_MAC_BUNDLE").is_none() {
        return;
    }
    assert_eq!(env::var("CARGO_CFG_TARGET_OS").unwrap(), "macos");
    println!("cargo:rustc-cfg=mac_bundle");
    let mut sources = vec![
        "ScannerBridge.swift",
        "../macos/Sources/BrazierMac/Connections/PairingScanner.swift",
    ];
    let mut swiftc = Command::new("swiftc");
    if let Ok(frameworks) = env::var("BRAZIER_SPARKLE_DIR") {
        sources.extend([
            "SparkleBridge.swift",
            "../macos/Sources/BrazierMac/App/UpdaterDisplay.swift",
        ]);
        swiftc.args(["-F", &frameworks]);
        println!("cargo:rerun-if-changed=../macos/Package.resolved");
        println!("cargo:rustc-cfg=sparkle");
        println!("cargo:rustc-link-search=framework={frameworks}");
        println!("cargo:rustc-link-lib=framework=Sparkle");
        println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path/../Frameworks");
    }
    for source in &sources {
        println!("cargo:rerun-if-changed={source}");
    }
    let object = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("AppKitBridge.o");
    let status = swiftc
        .args([
            "-parse-as-library",
            "-whole-module-optimization",
            "-O",
            "-emit-object",
        ])
        .args(sources)
        .arg("-o")
        .arg(&object)
        .status()
        .expect("Run Swift compiler");
    assert!(status.success(), "Could not build the AppKit bridges");
    println!("cargo:rustc-link-arg={}", object.display());
    println!("cargo:rustc-link-search=native=/usr/lib/swift");
}
