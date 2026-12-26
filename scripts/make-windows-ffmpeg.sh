#!/bin/sh
# Cross-build the small ffmpeg that goes with the Windows host: only what the
# host uses on NVIDIA cards, plus `ffmpeg-fernlicht.patch`. Needs git, make,
# nasm, pkg-config and mingw-w64 (including g++ and recent WinRT headers).
# Use --bench for a separate binary with synthetic input and file output.
set -eu
cd "$(dirname "$0")/.."
self=$PWD/scripts/make-windows-ffmpeg.sh
patch=$PWD/scripts/ffmpeg-fernlicht.patch
mkdir -p target/ffmpeg
cd target/ffmpeg
work=$PWD
build=build
output=fernlicht-ffmpeg.exe
case "${1:-}" in
    '') ;;
    --bench) build=benchmark; output=fernlicht-bench.exe ;;
    *) echo "usage: $0 [--bench]" >&2; exit 2 ;;
esac
set --
if [ "$build" = benchmark ]; then
    # The full FFmpeg renders the text scene once. Let all encoders and the
    # quality metric read those identical pixels without re-running drawtext.
    set -- --enable-filter=testsrc2,trim,tpad,color --enable-protocol=file \
        --enable-demuxer=yuv4mpegpipe --enable-decoder=rawvideo
fi

fetch() { git -c advice.detachedHead=false clone -q --depth 1 --branch "$1" "$2" "$3" 2>&1; }
# Newer headers would want a newer graphics driver (these: 570).
[ -d nv-codec-headers ] ||
    fetch n13.0.19.1 https://github.com/FFmpeg/nv-codec-headers.git nv-codec-headers
[ -d source ] || fetch n9.1 https://github.com/FFmpeg/FFmpeg.git source
if ! cmp -s "$patch" applied.patch; then
    git -C source checkout -q -- .
    git -C source clean -fdq # files that an earlier patch has added
    git -C source apply "$patch"
    cp "$patch" applied.patch
fi

# What is switched on below: what the host needs, and wrapped_avframe for its
# first try of the capture, which encodes nothing.
if ! cmp -s "$self" "$build/made-by.sh"; then
    make -s -C nv-codec-headers PREFIX="$work/headers" install
    rm -rf "$build"
    mkdir "$build"
    cd "$build"
    PKG_CONFIG_LIBDIR="$work/headers/lib/pkgconfig" ../source/configure \
        --arch=x86_64 --target-os=mingw32 --enable-cross-compile \
        --cross-prefix=x86_64-w64-mingw32- --pkg-config=pkg-config \
        --disable-everything --disable-autodetect --disable-doc --disable-debug \
        --disable-ffplay --disable-ffprobe --disable-swresample --disable-network \
        --enable-ffnvcodec --enable-nvenc --enable-d3d11va \
        --enable-indev=lavfi --enable-decoder=wrapped_avframe \
        --enable-filter=gfxcapture,ddagrab,select,setpts,metadata,scale_d3d11,scale,format,null,hwdownload \
        --enable-encoder=h264_nvenc,hevc_nvenc,av1_nvenc,wrapped_avframe \
        --enable-muxer=flv,null --enable-protocol=pipe \
        --extra-ldflags="-static" "$@" > configure.log
    cp "$self" made-by.sh
    cd ..
fi
make -s -C "$build" -j"${JOBS:-$(getconf _NPROCESSORS_ONLN)}" ffmpeg.exe > "$build/make.log" 2>&1 ||
    { tail -n 20 "$build/make.log" >&2; exit 1; }
cp "$build/ffmpeg.exe" "$output"
ls -lh "$work/$output"
