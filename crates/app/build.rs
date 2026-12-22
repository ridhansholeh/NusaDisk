fn main() {
    println!("cargo:rerun-if-changed=nusadisk.rc");
    println!("cargo:rerun-if-changed=../../assets/brand/nusadisk.ico");

    #[cfg(target_os = "windows")]
    {
        embed_resource::compile("nusadisk.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("failed to embed Windows icon resource");
    }
}
