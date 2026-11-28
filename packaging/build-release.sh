#!/usr/bin/env bash
# Builds the single-file release binaries dist/carplay-x86_64 and dist/carplay-aarch64, and
# next to each its symbols and line tables (dist/carplay-<arch>.debug, for perf and gdb; not
# needed to run it).
#
# Each is one ELF with SDL2, FFmpeg (decoders only), libopus and libdbus linked statically;
# it needs glibc 2.31 or newer and nothing else from the system at start-up. SDL loads its
# display and sound backends (X11, Wayland, KMSDRM, PulseAudio, PipeWire, ALSA) with dlopen
# when the window or audio opens. See docs/building.md.
#
# Usage: packaging/build-release.sh [--test] [x86_64] [aarch64]
#
#   (no architecture)  both
#   --test             first run carplay-media's tests with the static libraries (x86_64)
#
# Needs podman on an x86_64 Linux host; everything else happens in a Debian 11 container
# (packaging/Containerfile, built on first use and cached by podman). Environment:
#
#   CARPLAY_EMBED_IDENTITY_DIR  MFi identity to embed (default: identities/offline-mfi if
#                               present, else the public development identity in identities/dev-identity/)
#   CARPLAY_PKG_CACHE           where the crates.io download cache lives
#                               (default: target/pkg-cache)
#   CONTAINER_ENGINE            default podman
set -euo pipefail

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
engine=${CONTAINER_ENGINE:-podman}
image=localhost/carplay-release-build:latest
cache=${CARPLAY_PKG_CACHE:-$repo/target/pkg-cache}

test=0
arches=()
for arg in "$@"; do
    case $arg in
        --test) test=1 ;;
        x86_64 | aarch64) arches+=("$arg") ;;
        -h | --help)
            sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'
            exit 0
            ;;
        *)
            echo "build-release.sh: unknown argument: $arg (try --help)" >&2
            exit 2
            ;;
    esac
done
if [[ ${#arches[@]} -eq 0 ]]; then
    arches=(x86_64 aarch64)
fi

if [[ $(uname -m) != x86_64 ]]; then
    echo "build-release.sh: the build container is x86_64 (aarch64 is cross-compiled)" >&2
    exit 1
fi

"$engine" build -t "$image" -f "$repo/packaging/Containerfile" "$repo/packaging"

mkdir -p "$cache/registry" "$repo/dist"
run_args=(
    --rm
    # Keeps SELinux hosts (Fedora) from blocking the bind mounts; no effect elsewhere.
    --security-opt label=disable
    -v "$repo:/src"
    -v "$cache/registry:/usr/local/cargo/registry"
    -w /src
)
if [[ -n ${CARPLAY_EMBED_IDENTITY_DIR:-} ]]; then
    identity=$(cd "$CARPLAY_EMBED_IDENTITY_DIR" && pwd)
    run_args+=(-v "$identity:/identity:ro" -e CARPLAY_EMBED_IDENTITY_DIR=/identity)
fi
if [[ -t 1 ]]; then
    run_args+=(-t)
fi

inner=(packaging/build-in-container.sh)
if [[ $test -eq 1 ]]; then
    inner+=(--test)
fi
"$engine" run "${run_args[@]}" "$image" "${inner[@]}" "${arches[@]}"
