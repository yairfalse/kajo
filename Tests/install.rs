//! `make install` never replaces an app that the caller did not name.
#![cfg(target_os = "macos")]

use std::{fs, path::Path, process::Command};

/// Install a made-up build into a made-up home, with these settings.
fn install(home: &Path, settings: &[&str]) -> (bool, String) {
    let build = home.join("build");
    fs::create_dir_all(build.join("Kajo.app")).unwrap();
    for file in [
        "Kajo.app/new",
        "kajo",
        "kajo-git",
        "kajo-workflow",
        "kajo-host",
    ] {
        fs::write(build.join(file), "").unwrap();
    }
    let output = Command::new("make")
        .args(["-o", "build", "install", "KAJO_ENGINE=ghostty"])
        .arg(format!("HOME={}", home.display()))
        .arg(format!("MAC_DIR={}", build.display()))
        .args(settings)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        // From a make that runs this test.
        .env_remove("MAKEFLAGS")
        .env_remove("APPLICATIONS")
        .env_remove("PREFIX")
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr).into_owned();
    (output.status.success(), error)
}

#[test]
fn a_build_beside_the_installed_one_leaves_it_alone() {
    let home = std::env::temp_dir().join(format!("kajo-install-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    let (usual, beside) = (
        home.join("Applications/Kajo.app"),
        home.join("Applications/Beside/bin"),
    );
    let prefix = format!("PREFIX={}", beside.parent().unwrap().display());

    // This was the documented way when PREFIX held the app too. A new app in the usual
    // place would be opened before one in /Applications.
    for there in [false, true] {
        if there {
            fs::create_dir_all(&usual).unwrap();
        }
        let (done, error) = install(&home, &[&prefix]);
        assert!(!done && error.contains("APPLICATIONS="), "{error}");
        assert!(usual.exists() == there && !beside.exists());
        assert!(!usual.join("new").exists());
    }

    let (done, error) = install(
        &home,
        &[&prefix, &format!("APPLICATIONS={}", beside.display())],
    );
    assert!(done, "{error}");
    assert!(!usual.join("new").exists() && beside.join("Kajo.app/new").exists());
    assert!(beside.join("kajo-host").exists());

    // Without a PREFIX, or by its name, the usual one is meant.
    let (done, error) = install(&home, &[]);
    assert!(done, "{error}");
    assert!(usual.join("new").exists() && home.join(".local/bin/kajo").exists());
    fs::remove_dir_all(&home).unwrap();
}
