#!/usr/bin/env bash
# Puts the Linux release files from packaging/build-release.sh's output directory into OUT:
#
#   NAME-linux-x86_64, NAME-linux-aarch64     the binaries (dist/carplay-<arch>)
#   NAME-linux-<arch>.sha256                  their SHA-256, under those names
#   NOTICES-x86_64.txt, NOTICES-aarch64.txt   the licences of what each has built in
#   ffmpeg-*.tar.xz, opus-*.tar.gz,           the FFmpeg and libopus source the notices point
#   ffmpeg-configure-<arch>.log               to, with FFmpeg's configure logs (LGPL-2.1
#                                             section 6)
#
# The .debug files stay behind.
#
#   collect-linux.sh DIST OUT NAME
set -euo pipefail
dist=${1:?usage: collect-linux.sh DIST OUT NAME}
out=${2:?usage: collect-linux.sh DIST OUT NAME}
name=${3:?usage: collect-linux.sh DIST OUT NAME}

need() {
    [[ -f $1 ]] || { echo "::error::$1 is missing from the build's output."; exit 1; }
}

third_party=()
single() { # what, then the files a pattern matched
    local what=$1
    shift
    if [[ $# -ne 1 || ! -f $1 ]]; then
        echo "::error::Expected one $what in $dist/third-party, found: $*"
        exit 1
    fi
    third_party+=("$1")
}
single "FFmpeg source tarball" "$dist"/third-party/ffmpeg-*.tar.xz
single "libopus source tarball" "$dist"/third-party/opus-*.tar.gz
for arch in x86_64 aarch64; do
    need "$dist/carplay-$arch"
    need "$dist/NOTICES-$arch.txt"
    need "$dist/third-party/ffmpeg-configure-$arch.log"
    third_party+=("$dist/third-party/ffmpeg-configure-$arch.log")
done

mkdir -p "$out"
for arch in x86_64 aarch64; do
    cp "$dist/carplay-$arch" "$out/$name-linux-$arch"
    cp "$dist/NOTICES-$arch.txt" "$out/"
    (cd "$out" && sha256sum "$name-linux-$arch" > "$name-linux-$arch.sha256")
done
cp "${third_party[@]}" "$out/"
(cd "$out" && sha256sum -c ./*.sha256 && ls -l)
