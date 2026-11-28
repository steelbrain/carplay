#!/usr/bin/env bash
# Runs inside the image from packaging/Containerfile, started by packaging/build-release.sh
# with the repository at /src: builds dist/carplay-<arch> for each architecture given and
# checks that it needs nothing but glibc.
#
# Usage: build-in-container.sh [--test] <x86_64|aarch64>...
set -euo pipefail
# Owner-only files: with a real MFi identity embedded, the binaries carry its private key.
umask 077

cd /src
export CARGO_TARGET_DIR=/src/target/pkg
# Libraries a release binary may need: glibc's and libgcc_s (Rust's unwinder).
allowed_needed=(libc.so.6 libm.so.6 libdl.so.2 libpthread.so.0 librt.so.1 libutil.so.1
    libgcc_s.so.1 ld-linux-x86-64.so.2 ld-linux-aarch64.so.1)

is_allowed() {
    local lib
    for lib in "${allowed_needed[@]}"; do
        [[ $lib == "$1" ]] && return 0
    done
    return 1
}

# The GNU build ID of an ELF file (empty if it has none).
build_id() {
    readelf -n "$1" | sed -n 's/.*Build ID: *//p'
}

# Sets the environment for building for $1: the static FFmpeg and libopus from the image,
# and for aarch64 the cross toolchain and the arm64 development files (for SDL's cmake).
target_env() {
    local arch=$1
    export PKG_CONFIG_PATH=/opt/carplay-deps/$arch/lib/pkgconfig
    case $arch in
        x86_64)
            triple=x86_64-unknown-linux-gnu
            tool=
            ;;
        aarch64)
            triple=aarch64-unknown-linux-gnu
            tool=aarch64-linux-gnu-
            export PKG_CONFIG_LIBDIR=/usr/lib/aarch64-linux-gnu/pkgconfig:/usr/share/pkgconfig
            export PKG_CONFIG_ALLOW_CROSS=1
            export CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc
            export CXX_aarch64_unknown_linux_gnu=aarch64-linux-gnu-g++
            export AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar
            export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
            ;;
        *)
            echo "unknown architecture: $arch" >&2
            exit 2
            ;;
    esac
}

test=0
arches=()
for arg in "$@"; do
    case $arg in
        --test) test=1 ;;
        *) arches+=("$arg") ;;
    esac
done

rustc --version
# The image built SDL from the sdl2-sys crate its Containerfile names; the sdl2-sys whose
# Rust bindings are compiled in (the one in Cargo.lock) must be that crate.
lock_sdl2_sys=$(sed -n '/^name = "sdl2-sys"$/,/^$/s/^checksum = "\(.*\)"$/\1/p' Cargo.lock)
image_sdl2_sys=$(sha256sum /usr/local/src/carplay-deps/sdl2-sys-*.crate | cut -d' ' -f1)
if [[ $lock_sdl2_sys != "$image_sdl2_sys" ]]; then
    echo "Cargo.lock's sdl2-sys is not the one the image built SDL from: update" \
        "SDL2_SYS_VERSION and SDL2_SYS_SHA256 in packaging/Containerfile" >&2
    exit 1
fi
if [[ $test -eq 1 ]]; then
    # Decoding through the static FFmpeg, encoding through the static libopus, and the
    # window and sound through the static SDL (offscreen video, dummy audio).
    (
        target_env x86_64
        cargo test --release --locked -p carplay-media --features vendored --target "$triple" \
            --lib --test decode --test sdl_backends
    )
fi

mkdir -p dist/third-party
for arch in "${arches[@]}"; do
    (
        target_env "$arch"
        cargo build --release --locked -p carplay --features vendored --target "$triple"

        bin=$CARGO_TARGET_DIR/$triple/release/carplay
        out=dist/carplay-$arch
        # New files, so the umask applies (a file kept from an earlier run keeps its mode).
        rm -f "$out" "$out.debug" "$out.sha256"
        # The line tables and the symbol table go to $out.debug (debug sections
        # zlib-compressed); the shipped binary has neither and names that file in its
        # .gnu_debuglink section. perf, gdb and Rust's panic backtraces read it from the
        # binary's directory, perf also by build ID after `perf buildid-cache -a`.
        "${tool}objcopy" --only-keep-debug --compress-debug-sections=zlib "$bin" "$out.debug"
        "${tool}strip" --strip-all -o "$out" "$bin"
        "${tool}objcopy" --add-gnu-debuglink="$out.debug" "$out"
        sha256sum "$out" | sed 's|dist/||' > "$out.sha256"

        needed=$(readelf -d "$out" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p')
        for lib in $needed; do
            if ! is_allowed "$lib"; then
                echo "$out needs $lib, which is not part of glibc" >&2
                exit 1
            fi
        done
        glibc=$("${tool}objdump" -T "$out" | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1)
        if [[ -z $(build_id "$out") || $(build_id "$out") != $(build_id "$out.debug") ]]; then
            echo "$out and $out.debug do not carry the same build ID" >&2
            exit 1
        fi
        echo
        echo "== $out"
        file "$out"
        echo "NEEDED: ${needed//$'\n'/ }"
        echo "newest glibc symbol version: $glibc"
        echo "build ID: $(build_id "$out")"
        ls -l "$out" "$out.debug" "$bin"
    )
done

# The exact FFmpeg and libopus sources in the binaries (FFmpeg is LGPL-2.1-or-later and
# linked statically: its source goes with the binary).
cp /usr/local/src/carplay-deps/*.tar.* dist/third-party/
cp /opt/carplay-deps/x86_64/share/carplay-deps/ffmpeg-configure.log \
    dist/third-party/ffmpeg-configure-x86_64.log
cp /opt/carplay-deps/aarch64/share/carplay-deps/ffmpeg-configure.log \
    dist/third-party/ffmpeg-configure-aarch64.log

# A notices file per binary (crates/carplay-notices): the licences of FFmpeg and libopus
# from their sources, of the C libraries the -sys crates bundle (with the parts of SDL under
# licences of their own), of the fonts the home screen embeds (crates/carplay-ui), then of
# every Rust crate linked in. Its first section is the statement the LGPL asks for: that the
# binary uses FFmpeg under the LGPL, with the licence's text.
licences=$(mktemp -d)
ffmpeg_tar=$(ls /usr/local/src/carplay-deps/ffmpeg-*.tar.xz)
opus_tar=$(ls /usr/local/src/carplay-deps/opus-*.tar.gz)
ffmpeg=$(basename "$ffmpeg_tar" .tar.xz)
opus=$(basename "$opus_tar" .tar.gz)
tar -xJf "$ffmpeg_tar" -C "$licences" "$ffmpeg/COPYING.LGPLv2.1"
tar -xzf "$opus_tar" -C "$licences" "$opus/COPYING"
for arch in "${arches[@]}"; do
    (
        target_env "$arch"
        cargo run --release --locked -q -p carplay-notices -- \
            --target "$triple" --features vendored \
            --extra "FFmpeg ${ffmpeg#ffmpeg-} (libavcodec, libavutil, libswresample), used under the GNU Lesser General Public License version 2.1 or later and linked statically. Its source code is third-party/$ffmpeg.tar.xz next to this file; third-party/ffmpeg-configure-$arch.log shows how it was built.=$licences/$ffmpeg/COPYING.LGPLv2.1" \
            --extra "libopus ${opus#opus-} (BSD-3-Clause), linked statically. Its source code is third-party/$opus.tar.gz.=$licences/$opus/COPYING" \
            --extra "SDL 2 (zlib), linked statically, with one change of ours (packaging/sdl2-pulseaudio-connect.patch in the receiver's source)=crate:sdl2-sys/SDL/LICENSE.txt" \
            --extra "HIDAPI, part of SDL 2, used under the BSD licence of the three it offers=crate:sdl2-sys/SDL/src/hidapi/LICENSE-bsd.txt" \
            --extra "yuv2rgb, part of SDL 2 (BSD-3-Clause)=crate:sdl2-sys/SDL/src/video/yuv2rgb/LICENSE" \
            --extra "libdbus, used under the Academic Free License 2.1, linked statically=crate:libdbus-sys/vendor/dbus/COPYING" \
            --extra "IBM Plex Sans, the home screen's font (SIL Open Font License 1.1), embedded=crates/carplay-ui/assets/IBMPlexSans-OFL.txt" \
            --extra "Noto Sans CJK SC and JP, the home screen's fonts for Chinese and Japanese (SIL Open Font License 1.1), embedded cut down to the characters it uses=crates/carplay-ui/assets/NotoSansCJK-OFL.txt" \
            --extra "once_cell's race module, part of ring (MIT OR Apache-2.0)=crate:ring/src/polyfill/once_cell/LICENSE-MIT" \
            --extra "fiat-crypto's field arithmetic, part of ring (Apache-2.0)=crate:ring/third_party/fiat/LICENSE" \
            > "dist/NOTICES-$arch.txt"
        echo "dist/NOTICES-$arch.txt: $(wc -l < "dist/NOTICES-$arch.txt") lines"
    )
done
rm -rf "$licences"
