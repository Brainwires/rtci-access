fn main() {
    println!("cargo:rerun-if-changed=native/virtual_display_macos.m");
    #[cfg(target_os = "macos")]
    {
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
            cc::Build::new()
                .file("native/virtual_display_macos.m")
                .flag("-fobjc-arc")
                .compile("rmd_virtual_display_macos");
            println!("cargo:rustc-link-lib=framework=Foundation");
            println!("cargo:rustc-link-lib=framework=CoreGraphics");
        }
    }
}
