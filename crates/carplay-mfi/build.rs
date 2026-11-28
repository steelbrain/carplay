//! With the `embedded-identity` feature, copies an identity into the build so the binary
//! carries it (see `src/embedded.rs`). The source, in order:
//!
//! 1. `$CARPLAY_EMBED_IDENTITY_DIR`, if set (it must hold both files);
//! 2. `identities/offline-mfi/` at the workspace root (git-ignored), if both files exist;
//! 3. `identities/dev-identity/`: the checked-in, self-signed development identity, which
//!    iPhones reject.
//!
//! Only a label for the source is recorded, never its path.

use std::path::{Path, PathBuf};

const CERTIFICATE: &str = "certificate.p7b";
const PRIVATE_KEY: &str = "identity.pk8";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CARPLAY_EMBED_IDENTITY_DIR");
    if std::env::var_os("CARGO_FEATURE_EMBEDDED_IDENTITY").is_none() {
        return;
    }
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("set by cargo"));
    let root = manifest
        .parent()
        .and_then(Path::parent)
        .expect("crate lives in <root>/crates/carplay-mfi")
        .to_path_buf();
    let identities = root.join("identities");
    let local = identities.join("offline-mfi");
    let dev = identities.join("dev-identity");

    let complete = |dir: &Path| dir.join(CERTIFICATE).is_file() && dir.join(PRIVATE_KEY).is_file();
    let (dir, kind) = if let Some(dir) = std::env::var_os("CARPLAY_EMBED_IDENTITY_DIR") {
        let dir = PathBuf::from(dir);
        assert!(
            complete(&dir),
            "CARPLAY_EMBED_IDENTITY_DIR must contain {CERTIFICATE} and {PRIVATE_KEY}"
        );
        (dir, "Supplied")
    } else {
        // Cargo reruns this script when anything under `identities/` changes and, while it
        // does not exist, on every build (a missing path counts as changed): that is how an
        // identity added after an earlier build is noticed, at the cost of recompiling this
        // crate on every build of a checkout without `identities/`. Watching the workspace
        // root for it instead made every build rerun the script, since the root holds
        // `target/`.
        println!("cargo:rerun-if-changed={}", identities.display());
        if complete(&local) {
            (local, "Supplied")
        } else {
            assert!(
                complete(&dev),
                "identities/dev-identity/ is missing from the workspace"
            );
            (dev, "Development")
        }
    };
    for name in [CERTIFICATE, PRIVATE_KEY] {
        println!("cargo:rerun-if-changed={}", dir.join(name).display());
    }

    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("set by cargo"));
    for name in [CERTIFICATE, PRIVATE_KEY] {
        std::fs::copy(dir.join(name), out.join(format!("embedded-{name}")))
            .unwrap_or_else(|e| panic!("copying the embedded identity's {name}: {e}"));
    }
    std::fs::write(
        out.join("embedded-source.rs"),
        format!("EmbeddedSource::{kind}\n"),
    )
    .expect("writing embedded-source.rs");
}
