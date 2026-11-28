//! Builds the libavcodec shim (`csrc/avshim.c`) and links libopus on Linux.
//!
//! The shim is compiled against the FFmpeg headers found through `pkg-config`, so the C
//! compiler (not hand-written Rust bindings) deals with struct layouts that differ between
//! FFmpeg versions. On other targets nothing is built: the crate's native backends are Linux-only.
//!
//! By default the system's shared libavcodec, libavutil and libopus are linked. With the
//! `vendored` feature they are linked statically instead, together with whatever their `.pc`
//! files list as private dependencies: `PKG_CONFIG_PATH` (or `PKG_CONFIG_PATH_<target>` when
//! cross-compiling) must point at `<prefix>/lib/pkgconfig` of a prefix outside `/usr` that
//! holds static builds of the three and of SDL 2, which sdl2-sys links from there
//! (`packaging/Containerfile` makes one). The `pkg-config` crate links anything under `/usr`
//! dynamically even when asked for static linking, so the build stops if a library was not
//! found as a `.a` archive in such a prefix.

use std::env;
use std::path::Path;
use std::process::ExitCode;

/// The libraries: `pkg-config` module, minimum version, link name. libavcodec 58 = FFmpeg
/// 4.0, the oldest release the shim is written for. libopus encodes the microphone for calls
/// and Siri.
const LIBRARIES: [(&str, &str, &str); 3] = [
    ("libavcodec", "58", "avcodec"),
    ("libavutil", "56", "avutil"),
    ("opus", "1.1", "opus"),
];

/// SDL 2, as for `LIBRARIES`: with `vendored`, sdl2-sys links it from the prefix (features
/// `static-link` and `use-pkgconfig`), and this only checks that it is a static build there.
/// sdl2-sys 0.39's bindings are for SDL 2.32.
const SDL: (&str, &str, &str) = ("sdl2", "2.32", "SDL2");

fn main() -> ExitCode {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=csrc/avshim.c");
    println!("cargo:rerun-if-changed=csrc/avshim.h");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return ExitCode::SUCCESS;
    }
    let vendored = env::var_os("CARGO_FEATURE_VENDORED").is_some();

    let config = |min_version| {
        let mut config = pkg_config::Config::new();
        config.atleast_version(min_version).statik(vendored);
        config
    };
    let mut include_paths = Vec::new();
    let checked = LIBRARIES.iter().chain(vendored.then_some(&SDL));
    for &(module, min_version, link_name) in checked {
        // Only looked up here: the shim's own archive must come first on the link line, before
        // the libraries it calls (a linker drops a shared library no earlier object needs).
        let found = match config(min_version).cargo_metadata(false).probe(module) {
            Ok(found) => found,
            Err(err) => {
                println!(
                    "cargo:warning={module} >= {min_version} not found through pkg-config: {err}"
                );
                if vendored {
                    eprintln!("{VENDORED_HELP}");
                } else {
                    eprintln!("{}", system_help(module));
                }
                return ExitCode::FAILURE;
            }
        };
        if vendored && !has_static_archive(&found.link_paths, link_name) {
            println!(
                "cargo:warning=vendored: no lib{link_name}.a outside /usr in the link paths \
                 pkg-config gave for {module} ({:?})",
                found.link_paths
            );
            eprintln!("{VENDORED_HELP}");
            return ExitCode::FAILURE;
        }
        if module != SDL.0 {
            include_paths.extend(found.include_paths);
        }
    }

    let mut build = cc::Build::new();
    build
        .file("csrc/avshim.c")
        .include("csrc")
        .std("c11")
        .warnings(true)
        .extra_warnings(true);
    for path in &include_paths {
        build.include(path);
    }
    build.compile("carplay_avshim");
    for (module, min_version, _) in LIBRARIES {
        if let Err(err) = config(min_version).probe(module) {
            println!("cargo:warning={module}: {err}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

const VENDORED_HELP: &str = "carplay-media's `vendored` feature links SDL 2, libavcodec, \
    libavutil and libopus statically: build them as static libraries into a prefix outside \
    /usr (as packaging/Containerfile does) and set PKG_CONFIG_PATH to <prefix>/lib/pkgconfig. \
    packaging/build-release.sh does all of this in a container.";

fn system_help(module: &str) -> &'static str {
    if module == "opus" {
        "carplay-media needs the libopus development files. Install e.g. `libopus-dev` \
         (Debian/Ubuntu), `opus-devel` (Fedora) or `opus` (Arch)."
    } else {
        "carplay-media needs the FFmpeg development files (libavcodec, libavutil) and \
         pkg-config. Install e.g. `libavcodec-dev libavutil-dev` (Debian/Ubuntu) or `ffmpeg` \
         (Arch)."
    }
}

/// Whether `lib<name>.a` is in one of `dirs` outside `/usr`: the test the `pkg-config` crate
/// uses (with its default system root, `/usr`) to decide that it links a library statically.
fn has_static_archive(dirs: &[std::path::PathBuf], name: &str) -> bool {
    let archive = format!("lib{name}.a");
    dirs.iter()
        .any(|dir| !dir.starts_with(Path::new("/usr")) && dir.join(&archive).is_file())
}
