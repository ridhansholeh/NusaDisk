use super::*;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};

fn make_signed_fixture(
    data: &[u8],
    prehashed: bool,
    trusted_comment: &str,
) -> (String, String, Ed25519KeyPair) {
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let key_id = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];

    let mut pub_raw = Vec::with_capacity(42);
    pub_raw.extend_from_slice(b"Ed");
    pub_raw.extend_from_slice(&key_id);
    pub_raw.extend_from_slice(kp.public_key().as_ref());
    let pub_b64 = BASE64.encode(pub_raw);

    let (alg, sig) = if prehashed {
        let digest = Blake2b512::digest(data);
        (b"ED", kp.sign(&digest))
    } else {
        (b"Ed", kp.sign(data))
    };

    let mut sig_raw = Vec::with_capacity(74);
    sig_raw.extend_from_slice(alg);
    sig_raw.extend_from_slice(&key_id);
    sig_raw.extend_from_slice(sig.as_ref());

    let mut global_msg = Vec::with_capacity(64 + trusted_comment.len());
    global_msg.extend_from_slice(sig.as_ref());
    global_msg.extend_from_slice(trusted_comment.as_bytes());
    let global_sig = kp.sign(&global_msg);

    let minisig = format!(
        "untrusted comment: signature from nusadisk test\n{}\ntrusted comment: {}\n{}\n",
        BASE64.encode(sig_raw),
        trusted_comment,
        BASE64.encode(global_sig.as_ref()),
    );
    (pub_b64, minisig, kp)
}

#[test]
fn minisign_verifies_ed_and_prehashed_ed_signatures_and_rejects_tampering() {
    let payload = b"0123456789abcdef  NusaDisk-v0.2.0-windows-x64-setup.exe\n";

    let (pub_ed, sig_ed, _) = make_signed_fixture(payload, false, "timestamp:123 file:sums");
    verify_minisign_signature(&pub_ed, &sig_ed, payload).expect("Ed signature should verify");

    // Pubkey dalam format 2-baris .pub juga didukung.
    let pub_file = format!("untrusted comment: minisign public key\n{pub_ed}\n");
    verify_minisign_signature(&pub_file, &sig_ed, payload).expect("2-line pubkey ok");

    let (pub_pre, sig_pre, _) = make_signed_fixture(payload, true, "timestamp:456 file:sums");
    verify_minisign_signature(&pub_pre, &sig_pre, payload)
        .expect("ED prehashed signature should verify");

    // Tamper data -> gagal.
    let mut tampered_data = payload.to_vec();
    tampered_data[0] ^= 0x01;
    assert!(verify_minisign_signature(&pub_ed, &sig_ed, &tampered_data).is_err());

    // Tamper trusted comment -> global signature gagal.
    let tampered_comment = sig_ed.replace("timestamp:123", "timestamp:999");
    assert!(verify_minisign_signature(&pub_ed, &tampered_comment, payload).is_err());

    // Key mismatch -> ditolak.
    assert!(matches!(
        verify_minisign_signature(&pub_pre, &sig_ed, payload),
        Err(UpdaterError::SignatureVerificationFailed) | Err(UpdaterError::KeyIdMismatch)
    ));
}

#[test]
fn sha256sums_parser_and_file_verification() {
    let dir = std::env::temp_dir().join(format!("nusadisk-sha256-{}", uuid::Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    let file_path = dir.join("NusaDisk-v0.2.0-windows-x64-setup.exe");
    fs::write(&file_path, b"hello nusadisk release").unwrap();

    let digest = Sha256::digest(b"hello nusadisk release");
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let sums = format!(
        "{hex}  NusaDisk-v0.2.0-windows-x64-setup.exe\n\
             0000000000000000000000000000000000000000000000000000000000000000 *other.zip\n"
    );

    let parsed = parse_sha256sums(&sums, "NusaDisk-v0.2.0-windows-x64-setup.exe").unwrap();
    assert_eq!(parsed, hex);
    verify_file_sha256(&file_path, &parsed).expect("matching sha256 should pass");
    assert!(matches!(
        verify_file_sha256(
            &file_path,
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"
        ),
        Err(UpdaterError::ChecksumMismatch { .. })
    ));
    assert!(matches!(
        parse_sha256sums(&sums, "missing.zip"),
        Err(UpdaterError::ChecksumNotFound(_))
    ));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn semver_release_parsing_selects_installer_or_portable_and_skips_older_or_prerelease() {
    let json = r#"{
            "tag_name": "v0.2.0",
            "body": "Perbaikan performa dan stabilitas.",
            "html_url": "https://github.com/ridhansholeh/NusaDisk/releases/tag/v0.2.0",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "NusaDisk-v0.2.0-windows-x64-setup.exe",
                    "browser_download_url": "https://github.com/ridhansholeh/NusaDisk/releases/download/v0.2.0/NusaDisk-v0.2.0-windows-x64-setup.exe",
                    "size": 123456
                },
                {
                    "name": "NusaDisk-v0.2.0-windows-x64-portable.zip",
                    "browser_download_url": "https://github.com/ridhansholeh/NusaDisk/releases/download/v0.2.0/NusaDisk-v0.2.0-windows-x64-portable.zip",
                    "size": 234567
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.com/ridhansholeh/NusaDisk/releases/download/v0.2.0/SHA256SUMS.txt",
                    "size": 256
                },
                {
                    "name": "SHA256SUMS.txt.minisig",
                    "browser_download_url": "https://github.com/ridhansholeh/NusaDisk/releases/download/v0.2.0/SHA256SUMS.txt.minisig",
                    "size": 312
                }
            ]
        }"#;

    let inst = parse_github_release_json(json, "0.1.0", InstallMode::Installer)
        .unwrap()
        .expect("installer update expected");
    assert_eq!(inst.version, "0.2.0");
    assert_eq!(inst.asset_name, "NusaDisk-v0.2.0-windows-x64-setup.exe");

    let port = parse_github_release_json(json, "0.1.0", InstallMode::Portable)
        .unwrap()
        .expect("portable update expected");
    assert_eq!(port.asset_name, "NusaDisk-v0.2.0-windows-x64-portable.zip");

    // Versi sama atau lebih baru -> tidak ada update.
    assert!(
        parse_github_release_json(json, "0.2.0", InstallMode::Installer)
            .unwrap()
            .is_none()
    );
    assert!(
        parse_github_release_json(json, "0.3.0", InstallMode::Installer)
            .unwrap()
            .is_none()
    );

    // Prerelease dilewati.
    let prerelease_json = json.replace("\"prerelease\": false", "\"prerelease\": true");
    assert!(
        parse_github_release_json(&prerelease_json, "0.1.0", InstallMode::Installer)
            .unwrap()
            .is_none()
    );
}

#[test]
fn download_url_validation_rejects_http_and_foreign_hosts() {
    assert!(
        validate_github_https_url(
            "https://github.com/ridhansholeh/NusaDisk/releases/download/v0.2.0/app.exe"
        )
        .is_ok()
    );
    assert!(validate_github_https_url("https://objects.githubusercontent.com/abc/def").is_ok());
    assert!(
        validate_github_https_url(
            "http://github.com/ridhansholeh/NusaDisk/releases/download/v0.2.0/app.exe"
        )
        .is_err()
    );
    assert!(validate_github_https_url("https://evil.example.com/app.exe").is_err());
    assert!(validate_github_https_url("https://github.com.evil.com/app.exe").is_err());
}

#[test]
fn linux_modes_use_the_appimage_asset() {
    for mode in [InstallMode::AppImage, InstallMode::LinkOnly] {
        assert_eq!(
            expected_asset_name("0.3.0", mode),
            "NusaDisk-v0.3.0-linux-x64.AppImage"
        );
    }
}

#[test]
fn windows_packages_download_to_the_temporary_folder() {
    let folder = std::env::temp_dir().join("NusaDisk-update").join("0.3.0");
    for mode in [InstallMode::Installer, InstallMode::Portable] {
        let path = download_path(mode, "0.3.0", "a.exe", None).unwrap();
        assert_eq!(path, folder.join("a.exe"));
    }
}

#[test]
fn failures_are_grouped_by_what_the_user_can_do() {
    let mismatch = UpdaterError::ChecksumMismatch {
        expected: "a".into(),
        actual: "b".into(),
    };
    for (err, failure) in [
        (mismatch, UpdateFailure::Unverified),
        (UpdaterError::KeyIdMismatch, UpdateFailure::Unverified),
        (
            UpdaterError::MissingAsset("a.exe".into()),
            UpdateFailure::IncompleteRelease,
        ),
        (
            UpdaterError::Io(std::io::ErrorKind::StorageFull.into()),
            UpdateFailure::Storage,
        ),
        (
            UpdaterError::UnsupportedPlatform,
            UpdateFailure::Unsupported,
        ),
    ] {
        assert_eq!(err.failure(), failure, "{err}");
    }
}

#[cfg(target_os = "linux")]
mod appimage {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nusadisk-{name}-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    fn names(dir: &Path) -> Vec<String> {
        let entries = fs::read_dir(dir).unwrap();
        entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    #[test]
    fn replacing_keeps_the_name_and_makes_it_executable() {
        let dir = temp_dir("replace");
        let target = dir.join("My NusaDisk.AppImage");
        let part = download_path(InstallMode::AppImage, "0.3.0", "x.AppImage", Some(&target));
        let part = part.unwrap();
        assert_eq!(part.parent(), Some(dir.as_path()));
        fs::write(&target, "old").unwrap();
        fs::write(&part, "new").unwrap();

        replace_appimage(&part, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new");
        let mode = fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        assert_eq!(names(&dir), ["My NusaDisk.AppImage"]);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_unused_download_is_removed_but_nothing_else() {
        let dir = temp_dir("leftover");
        let program = dir.join("NusaDisk.AppImage");
        fs::write(&program, "old").unwrap();
        let part = download_path(InstallMode::AppImage, "0.3.0", "x", Some(&program)).unwrap();
        fs::write(&part, "new").unwrap();

        // Bisa jadi sedang diunduh oleh NusaDisk lain.
        remove_download_beside(&program);
        assert!(part.exists());

        let yesterday = std::time::SystemTime::now() - Duration::from_secs(24 * 60 * 60);
        let file = fs::File::options().write(true).open(&part).unwrap();
        file.set_modified(yesterday).unwrap();
        remove_download_beside(&program);
        remove_download_beside(&program);
        assert_eq!(names(&dir), ["NusaDisk.AppImage"]);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_replacement_leaves_the_old_program() {
        let dir = temp_dir("replace-fail");
        // Folder berisi: `rename` pasti gagal, juga bagi root.
        let target = dir.join("NusaDisk.AppImage");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("content"), "old").unwrap();
        let part = dir.join(".NusaDisk-update.part");
        fs::write(&part, "new").unwrap();

        assert!(replace_appimage(&part, &target).is_err());
        assert_eq!(fs::read(target.join("content")).unwrap(), b"old");

        fs::remove_dir_all(&dir).unwrap();
    }

    /// Terminal atau pengelola file yang berupa AppImage mewariskan `APPIMAGE` miliknya.
    #[test]
    fn only_the_appimage_that_holds_this_program_counts() {
        let dir = temp_dir("own");
        let file = dir.join("NusaDisk.AppImage");
        fs::write(&file, "").unwrap();
        let mount = dir.join("mount");
        fs::create_dir_all(mount.join("usr/bin")).unwrap();
        let exe = mount.join("usr/bin/nusadisk");

        let own = |file: &Path, mount: &Path| own_appimage(Some(file), Some(mount), &exe);
        assert_eq!(own(&file, &mount), Some(file.clone()));
        assert_eq!(own(&file, &dir.join("other")), None);
        assert_eq!(own(&dir.join("moved.AppImage"), &mount), None);
        assert_eq!(own_appimage(None, None, &exe), None);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_read_only_folder_only_gets_a_link() {
        let dir = temp_dir("read-only");
        let file = dir.join("NusaDisk.AppImage");
        fs::write(&file, "").unwrap();

        assert_eq!(appimage_install_mode(None), InstallMode::LinkOnly);
        assert_eq!(appimage_install_mode(Some(&file)), InstallMode::AppImage);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        // Root boleh menulis di mana saja.
        if fs::write(dir.join("probe"), "").is_err() {
            assert_eq!(appimage_install_mode(Some(&file)), InstallMode::LinkOnly);
        }

        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Path dikirim sebagai argumen, jadi isinya tidak pernah dijalankan sebagai perintah.
    #[test]
    fn restart_waits_for_the_old_process() {
        let dir = temp_dir("restart");
        let program = dir.join("a b$(touch injected)\"'.AppImage");
        fs::write(&program, "#!/bin/sh\necho started > \"$0.log\"\n").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let log = dir.join("a b$(touch injected)\"'.AppImage.log");
        let mut old = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();

        let mut waiting = restart_after(old.id(), &program).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!log.exists(), "started while the old process was running");
        old.kill().unwrap();
        old.wait().unwrap();
        assert!(waiting.wait().unwrap().success());
        assert_eq!(fs::read_to_string(&log).unwrap(), "started\n");
        assert_eq!(names(&dir).len(), 2);

        fs::remove_dir_all(&dir).unwrap();
    }
}
