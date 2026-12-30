#!/usr/bin/env bash
# Membangun ffmpeg.exe (LGPL) yang hanya bisa mendekode, untuk paket Windows.
#
# Pemakaian (Ubuntu 22.04):
#   build-ffmpeg.sh <folder keluaran>
#
# Paket yang dibutuhkan: gcc g++ make mingw-w64 libz-mingw-w64-dev nasm meson
# ninja-build pkg-config curl ca-certificates xz-utils
set -euo pipefail

if [ $# -ne 1 ]; then
  sed -n '2,8p' "$0" >&2
  exit 2
fi
mkdir -p "$1"
out_dir=$(cd "$1" && pwd)

# Saat memperbarui, periksa tanda tangan sumbernya, lalu samakan alamatnya di
# THIRD_PARTY_NOTICES.md.
ffmpeg_url=https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz
ffmpeg_sha256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
dav1d_url=https://downloads.videolan.org/pub/videolan/dav1d/1.6.0/dav1d-1.6.0.tar.xz
dav1d_sha256=bf6e056c1260cd0de03bacc41a49c738809750c7c3544ec2629070dc512562b7

target=x86_64-w64-mingw32
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Sumber dikunci ke satu versi dan diperiksa sebelum dipakai.
fetch() {
  local url=$1 sha256=$2 dir=$3
  curl -fsSL --retry 5 --retry-all-errors -o "$dir.tar.xz" "$url"
  echo "$sha256  $dir.tar.xz" | sha256sum --check --quiet
  mkdir "$dir"
  tar -xJf "$dir.tar.xz" -C "$dir" --strip-components=1
}

fetch "$ffmpeg_url" "$ffmpeg_sha256" "$work/ffmpeg"
fetch "$dav1d_url" "$dav1d_sha256" "$work/dav1d"

cd "$work/dav1d"
meson setup build --cross-file "package/crossfiles/$target.meson" \
  --prefix="$work/prefix" --libdir=lib --default-library=static --buildtype=release \
  -Denable_tools=false -Denable_tests=false
ninja -C build install

# Semua dekoder, demuxer, dan parser bawaan ikut. Selebihnya hanya yang dipakai
# `playback.rs` dan `thumbnail.rs`. Filter di baris kedua disisipkan ffmpeg sendiri
# untuk video yang minta dipotong atau diputar.
cd "$work/ffmpeg"
PKG_CONFIG_LIBDIR=$work/prefix/lib/pkgconfig ./configure \
  --arch=x86_64 --target-os=mingw32 --cross-prefix="$target-" \
  --pkg-config=pkg-config --pkg-config-flags=--static \
  --fatal-warnings --enable-version3 \
  --disable-autodetect --disable-debug --disable-doc \
  --disable-ffplay --disable-ffprobe --disable-avdevice \
  --enable-w32threads --enable-zlib --enable-libdav1d --enable-d3d11va --enable-dxva2 \
  --disable-encoders --enable-encoder=png,rawvideo,pcm_f32le \
  --disable-muxers --enable-muxer=image2pipe,rawvideo,pcm_f32le \
  --disable-protocols --enable-protocol=file,pipe,http,tcp \
  --disable-filters \
  --enable-filter=scale,fps,setsar,format,aformat,aresample,null,anull,trim,atrim \
  --enable-filter=crop,transpose,hflip,vflip,rotate \
  --extra-cflags=-fstack-protector-strong --extra-ldflags="-static -fstack-protector-strong"
make -j"$(nproc)" ffmpeg.exe
"$target-strip" ffmpeg.exe

install -m755 ffmpeg.exe "$out_dir/ffmpeg.exe"
{
  cat COPYING.LGPLv3
  printf '\n\n==== dav1d ====\n\n'
  cat "$work/dav1d/COPYING"
  printf '\n\n==== mingw-w64 ====\n\n'
  cat /usr/share/doc/mingw-w64-common/copyright
} > "$out_dir/FFMPEG-LICENSE.txt"
sha256sum "$out_dir/ffmpeg.exe"
