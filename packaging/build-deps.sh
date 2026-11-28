#!/bin/sh
# Builds static libopus, a decoders-only static FFmpeg and static SDL 2 for one architecture
# into /opt/carplay-deps/<arch>. Runs inside the image while it is built
# (packaging/Containerfile), from the sources the Containerfile downloaded and checked.
#
# Usage: carplay-build-deps <x86_64|aarch64> <ffmpeg version> <opus version> <sdl2-sys version>
set -eu

arch=$1
ffmpeg_version=$2
opus_version=$3
sdl2_sys_version=$4
src=/usr/local/src/carplay-deps
prefix=/opt/carplay-deps/$arch
jobs=$(nproc)

case $arch in
    x86_64)
        opus_host=
        ffmpeg_cross=
        sdl_cross=
        ;;
    aarch64)
        opus_host=--host=aarch64-linux-gnu
        ffmpeg_cross="--enable-cross-compile --arch=aarch64 --target-os=linux
            --cross-prefix=aarch64-linux-gnu-"
        sdl_cross="-DCMAKE_SYSTEM_NAME=Linux -DCMAKE_SYSTEM_PROCESSOR=aarch64
            -DCMAKE_C_COMPILER=aarch64-linux-gnu-gcc -DCMAKE_CXX_COMPILER=aarch64-linux-gnu-g++"
        ;;
    *)
        echo "unknown architecture: $arch" >&2
        exit 1
        ;;
esac

work=$(mktemp -d)
cd "$work"

# libopus: the microphone encoder (calls and Siri).
tar -xzf "$src/opus-$opus_version.tar.gz"
cd "opus-$opus_version"
# shellcheck disable=SC2086 # $opus_host is empty or one word
./configure --prefix="$prefix" $opus_host --enable-static --disable-shared --with-pic \
    --disable-doc --disable-extra-programs
make -j"$jobs"
make install
cd "$work"

# FFmpeg: only the decoders the receiver uses (H.264, HEVC, AAC including AAC-ELD, ALAC,
# Opus). The Opus decoder needs libswresample, so that library stays. No --enable-gpl,
# --enable-version3 or --enable-nonfree: the result is LGPL-2.1-or-later. --disable-autodetect
# keeps out every optional system library (and threads, hence --enable-pthreads). A section
# per function and per variable lets the linker's --gc-sections (which rustc passes) drop
# what the receiver never calls from the objects it does pull in, as for the C code that
# cargo builds.
tar -xJf "$src/ffmpeg-$ffmpeg_version.tar.xz"
cd "ffmpeg-$ffmpeg_version"
# shellcheck disable=SC2086 # $ffmpeg_cross is a list of options
./configure --prefix="$prefix" $ffmpeg_cross \
    --extra-cflags='-ffunction-sections -fdata-sections' \
    --enable-static --disable-shared --enable-pic --enable-pthreads \
    --disable-autodetect --disable-programs --disable-doc --disable-network --disable-debug \
    --disable-avformat --disable-avdevice --disable-avfilter --disable-swscale \
    --disable-everything \
    --enable-decoder=h264,hevc,aac,alac,opus \
    | tee "$work/ffmpeg-configure.log"
grep -q '^License: LGPL version 2.1 or later' "$work/ffmpeg-configure.log"
make -j"$jobs"
make install
mkdir -p "$prefix/share/carplay-deps"
cp "$work/ffmpeg-configure.log" "$prefix/share/carplay-deps/ffmpeg-configure.log"
cd "$work"

# SDL 2: the source in the sdl2-sys crate, whose Rust bindings carplay-media uses (sdl2-sys
# links this build through pkg-config: the `sdl2` features `static-link` and
# `use-pkgconfig`), with our fix to its PulseAudio driver. The options follow sdl2-sys's own
# `bundled` build (Release, C99, -fcommon, static only), with a section per function and
# variable as above, and neither SDL2main nor SDL2_test, which nothing links. SDL loads every
# display and sound backend with dlopen at run time (its default with the development files
# present), so the archive needs only glibc.
tar -xzf "$src/sdl2-sys-$sdl2_sys_version.crate" "sdl2-sys-$sdl2_sys_version/SDL"
cd "sdl2-sys-$sdl2_sys_version/SDL"
patch -p1 < "$src/sdl2-pulseaudio-connect.patch"
if [ "$arch" = aarch64 ]; then
    # The backends' arm64 development files, which SDL's cmake finds through pkg-config.
    export PKG_CONFIG_LIBDIR=/usr/lib/aarch64-linux-gnu/pkgconfig:/usr/share/pkgconfig
fi
# shellcheck disable=SC2086 # $sdl_cross is a list of options
cmake -S . -B build $sdl_cross \
    -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$prefix" -DCMAKE_INSTALL_LIBDIR=lib \
    -DCMAKE_C_STANDARD=99 -DCMAKE_C_FLAGS='-fcommon -ffunction-sections -fdata-sections -fPIC' \
    -DSDL_SHARED=OFF -DSDL_STATIC=ON -DSDL_TEST=OFF -DSDL2_DISABLE_SDL2MAIN=ON \
    -DSDL2_DISABLE_UNINSTALL=ON
cmake --build build -j"$jobs"
cmake --install build

cd /
rm -rf "$work"
# Only static archives: nothing for the linker to pick up dynamically by mistake.
if find "$prefix/lib" -name '*.so*' | grep -q .; then
    echo "shared libraries in $prefix/lib" >&2
    exit 1
fi
echo "carplay-build-deps: $arch done"
ls -l "$prefix/lib"
