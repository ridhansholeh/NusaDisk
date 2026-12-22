fn main() {
    println!("cargo:rerun-if-changed=nusadisk.rc");
    println!("cargo:rerun-if-changed=../../assets/brand/nusadisk.ico");

    #[cfg(target_os = "windows")]
    {
        embed_resource::compile("nusadisk.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("failed to embed Windows icon resource");
        // Reserve a 16 MiB main-thread stack on Windows (default MSVC 1 MiB overflows
        // on deep GPUI dev-mode layout/paint trees). Committed lazily by the OS.
        println!("cargo:rustc-link-arg=/STACK:16777216");
    }
}
