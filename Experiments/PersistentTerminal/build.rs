use std::{env, path::PathBuf, process::Command};

// Cargo serializes builds in this OUT_DIR, but already-running dependents
// can still have either file mapped. Never truncate a published inode.
fn stage(source: &std::path::Path, target: &std::path::Path) -> std::io::Result<()> {
    let pending = target.with_extension("pending");
    std::fs::copy(source, &pending)?;
    std::fs::rename(pending, target)
}

fn main() {
    println!("cargo:rerun-if-env-changed=KAJO_VT_LIB_DIR");
    println!("cargo:rerun-if-env-changed=KAJO_VT_BESIDE_APP");
    if let Some(dir) = env::var_os("KAJO_VT_LIB_DIR") {
        let dir = PathBuf::from(dir);
        assert!(dir.is_absolute(), "KAJO_VT_LIB_DIR must be absolute");
        let dir = dir.canonicalize().expect("pinned libghostty-vt directory");
        let os = env::var("CARGO_CFG_TARGET_OS").expect("Cargo target OS");
        let arch = env::var("CARGO_CFG_TARGET_ARCH").expect("Cargo target architecture");
        let linux = os == "linux";
        let (program, args, file, digest) = if linux {
            // One qualified artifact per CPU architecture (docs/persistent-v0/validation.md).
            let digest = match arch.as_str() {
                "aarch64" => "549e7781f81375a07ba811a78b472a82bd7f339464aead165da13077017e286e",
                "x86_64" => "1f5decc7f43865aed286b82d63a30b9cdc4afbdcf560d1a45b57ebb4e849f4af",
                other => panic!("no libghostty-vt is qualified for Linux on {other:?}"),
            };
            ("sha256sum", &[][..], "libghostty-vt.so", digest)
        } else if os == "macos" && arch == "aarch64" {
            (
                "shasum",
                &["-a", "256"][..],
                "libghostty-vt.a",
                "b676f94d2dbb88e998fe75f15306346d380d0e7297f0fe97970c5edafae2a592",
            )
        } else {
            panic!("no libghostty-vt is qualified for {os} on {arch}");
        };
        let lib = dir
            .join(file)
            .canonicalize()
            .expect("provision the verified v0 test library");
        println!("cargo:rerun-if-changed={}", dir.join(file).display());
        println!("cargo:rerun-if-changed={}", lib.display());
        // rustc-link-arg does not propagate from an rlib to its consumers.
        // Give the linker a digest-specific name, not a generic -lghostty-vt
        // that could resolve another installation. Check the exact link input.
        let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
        let unique = format!("libghostty-vt-{digest}.so");
        let link_input = if linux {
            let copy = out.join(&unique);
            stage(&lib, &copy).expect("stage libghostty-vt for linking");
            copy
        } else {
            lib
        };
        let output = Command::new(program)
            .args(args)
            .arg(&link_input)
            .output()
            .expect("verify libghostty-vt SHA-256");
        assert!(
            output.status.success()
                && String::from_utf8_lossy(&output.stdout)
                    .split_whitespace()
                    .next()
                    == Some(digest),
            "unverified libghostty-vt; do not substitute a different ABI"
        );
        if !linux {
            println!("cargo:rustc-link-search=native={}", dir.display());
            println!("cargo:rustc-link-lib=static=ghostty-vt");
        } else {
            // The ELF loader asks for the embedded SONAME, not the digest
            // name used by the linker. Cargo puts this private OUT_DIR on
            // its test/run loader path, including for dependent binaries,
            // whereas this crate's rpath does not propagate to them.
            stage(&link_input, &out.join("libghostty-vt.so.1"))
                .expect("stage verified VT runtime for Cargo tests");
            println!("cargo:rustc-link-search=native={}", out.display());
            println!("cargo:rustc-link-lib=dylib:+verbatim={unique}");
            // A program that is given to others must not look in a folder of the machine
            // that built it: anyone could put a library there. The app's build says where
            // its library is instead (GHOSTTY_RPATH in the Makefile).
            if env::var_os("KAJO_VT_BESIDE_APP").is_none() {
                println!("cargo:rustc-link-arg=-Wl,-rpath,{}", dir.display());
            }
        }
    }
}
