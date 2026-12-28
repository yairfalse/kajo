//! `make install` never replaces an app that the caller did not name, and a build uses the
//! engine that was decided on. Both systems' rules are tried on either one.

use std::{fs, path::Path, process::Command};

/// Run make as on Linux. With `-n` it only prints.
fn linux(settings: &[&str]) -> (bool, String) {
    let output = Command::new("make")
        .args(["OS=Linux"])
        .args(settings)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        // From a make that runs this test.
        .env_remove("MAKEFLAGS")
        .env_remove("KAJO_ENGINE")
        .env_remove("KAJO_VT_LIB_DIR")
        .output()
        .unwrap();
    let said = [output.stdout, output.stderr].concat();
    let said = String::from_utf8_lossy(&said).into_owned();
    (output.status.success(), said)
}

#[test]
fn a_linux_build_has_the_engine_where_it_is_qualified() {
    let build = |settings: &[&str]| {
        let (done, said) =
            linux(&[&["-nB", "build", "KAJO_VT_LIB_DIR=/engine"], settings].concat());
        assert!(done, "{said}");
        let (engine, vte) = ("--features ghostty-pane", "--features linux-desktop");
        assert!(said.contains(engine) != said.contains(vte), "{said}");
        // Its host must not look for the engine in a folder of the building machine.
        assert!(said.contains(engine) == said.contains("KAJO_VT_BESIDE_APP=1 "));
        said.contains(engine)
    };
    assert!(build(&["ARCH=aarch64"]) && build(&["ARCH=x86_64"]));
    assert!(!build(&["ARCH=riscv64"]));
    assert!(!build(&["ARCH=aarch64", "KAJO_ENGINE=vte"]));
    // The source archive has the crates that such a build needs, and no others.
    let host = |settings: &[&str]| {
        let (done, said) = linux(&[&["-n", "source", "ARCH=aarch64"], settings].concat());
        assert!(done && said.contains("source.sh"), "{said}");
        let host = said.contains("--sync Experiments/PersistentTerminal/Cargo.toml");
        // Archives of the other engine say so in their names.
        assert!(host != said.contains("-vte.tar.gz"), "{said}");
        host
    };
    assert!(host(&[]) && !host(&["KAJO_ENGINE=vte"]));

    // Without the library it says so before it compiles anything, which would fail here.
    let missing = [
        "-B",
        "build",
        "ARCH=aarch64",
        "KAJO_VT_LIB_DIR=",
        "CARGO=false",
    ];
    let (done, said) = linux(&missing);
    assert!(!done && said.contains("KAJO_ENGINE=vte"), "{said}");
    let (done, said) = linux(&["-n", "build", "ARCH=aarch64", "KAJO_ENGINE=other"]);
    assert!(!done && said.contains("vte or ghostty"), "{said}");
}

#[test]
fn the_linux_packages_have_the_engine_with_every_notice_it_needs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let read = |file: &str| fs::read_to_string(root.join("packaging").join(file)).unwrap();
    for (file, engine) in [
        ("debian/rules", "export KAJO_ENGINE = ghostty"),
        ("rpm/kajo.spec", "make install KAJO_ENGINE=ghostty"),
    ] {
        let recipe = read(file);
        assert!(recipe.contains(engine), "{file} builds another engine");
        assert!(!recipe.contains("KAJO_ENGINE=vte"), "{file} builds VTE");
    }
    // What the engine's own list says is compiled into it, at the pinned revision.
    let notices = read("Ghostty-LICENSE");
    for holder in [
        "Mitchell Hashimoto",
        "The simdutf authors",
        "The Highway Project Authors",
        "The Wuffs Authors",
        "Jacob Sandlund",
        "Bjoern Hoehrmann",
        "Unicode, Inc.",
        "Zig contributors",
        "The Open Group",
    ] {
        assert!(notices.contains(holder), "no notice from {holder}");
    }
}

#[test]
fn a_linux_install_puts_the_engine_where_its_app_looks() {
    let home = std::env::temp_dir().join(format!("kajo-linux-install-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    let build = home.join("build");
    fs::create_dir_all(&build).unwrap();
    for file in [
        "kajo",
        "kajo-git",
        "kajo-workflow",
        "kajo-desktop",
        "kajo-host",
    ] {
        fs::write(build.join(file), "").unwrap();
    }
    fs::write(build.join("libghostty-vt.so.1"), "").unwrap();
    let install = |engine: &str, there: &Path| {
        let engine = format!("KAJO_ENGINE={engine}");
        let build = format!("LINUX_DIR={}", build.display());
        let there = format!("PREFIX={}", there.display());
        linux(&[
            "-o",
            "build",
            "install",
            "ARCH=aarch64",
            &engine,
            &build,
            &there,
        ])
    };

    let (there, vte) = (home.join("ghostty"), home.join("vte"));
    let (done, said) = install("ghostty", &there);
    assert!(done, "{said}");
    assert!(there.join("bin/kajo-host").exists());
    assert!(there.join("lib/kajo/libghostty-vt.so.1").exists());
    assert!(there.join("share/doc/kajo/Ghostty-LICENSE").exists());

    // VTE beside the engine's files would leave a host of another build in use.
    let (done, said) = install("vte", &there);
    assert!(!done && said.contains("aside"), "{said}");

    let (done, said) = install("vte", &vte);
    assert!(done, "{said}");
    assert!(vte.join("bin/kajo-desktop").exists() && !vte.join("bin/kajo-host").exists());
    assert!(!vte.join("lib").exists());
    fs::remove_dir_all(&home).unwrap();
}

/// Install a made-up build into a made-up home, with these settings.
#[cfg(target_os = "macos")]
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

#[cfg(target_os = "macos")]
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
