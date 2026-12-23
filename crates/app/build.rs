fn main() {
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=../../Cargo.toml");
    println!("cargo:rerun-if-changed=../../assets/brand/nusadisk.ico");

    #[cfg(target_os = "windows")]
    {
        use std::path::PathBuf;

        let manifest_dir = PathBuf::from(
            std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set"),
        );
        let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR must be set"));
        let icon_path = manifest_dir
            .join("../../assets/brand/nusadisk.ico")
            .to_string_lossy()
            .replace('\\', "/");

        let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_owned());
        let major: u16 = std::env::var("CARGO_PKG_VERSION_MAJOR")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let minor: u16 = std::env::var("CARGO_PKG_VERSION_MINOR")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let patch: u16 = std::env::var("CARGO_PKG_VERSION_PATCH")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);

        let rc_content = format!(
            r#"1 ICON "{icon_path}"

1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x00040004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "NusaDisk Contributors\0"
            VALUE "FileDescription", "NusaDisk\0"
            VALUE "FileVersion", "{version}\0"
            VALUE "InternalName", "nusadisk\0"
            VALUE "LegalCopyright", "MIT OR Apache-2.0\0"
            VALUE "OriginalFilename", "nusadisk.exe\0"
            VALUE "ProductName", "NusaDisk\0"
            VALUE "ProductVersion", "{version}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#
        );

        let rc_path = out_dir.join("nusadisk.rc");
        std::fs::write(&rc_path, rc_content).expect("failed to write generated nusadisk.rc");

        embed_resource::compile(&rc_path, embed_resource::NONE)
            .manifest_optional()
            .expect("failed to embed Windows icon and version info resource");
        // Reserve a 16 MiB main-thread stack on Windows (default MSVC 1 MiB overflows
        // on deep GPUI dev-mode layout/paint trees). Committed lazily by the OS.
        println!("cargo:rustc-link-arg=/STACK:16777216");
        // Delay-load winfsp-x64.dll so nusadisk.exe starts cleanly even when WinFsp
        // is not installed or lives outside the standard DLL search path.
        winfsp::build::winfsp_link_delayload();
    }
}
