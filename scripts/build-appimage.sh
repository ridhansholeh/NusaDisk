#!/usr/bin/env bash
# Membungkus NusaDisk dan ffmpeg menjadi satu AppImage x86_64.
#
# Pemakaian:
#   build-appimage.sh <versi> <nusadisk> <ffmpeg> <lisensi ffmpeg> <folder keluaran>
set -euo pipefail

if [ $# -ne 5 ]; then
  sed -n '2,5p' "$0" >&2
  exit 2
fi
version=$1 program=$2 ffmpeg=$3 ffmpeg_license=$4 out_dir=$5

repo=$(cd "$(dirname "$0")/.." && pwd)
app_id=io.github.ridhansholeh.NusaDisk
max_glibc=2.35 # Ubuntu 22.04
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Alat dikunci ke satu versi dan diperiksa sebelum dijalankan.
fetch() {
  local url=$1 sha256=$2 path=$3
  curl -fsSL --retry 5 --retry-all-errors -o "$path" "$url"
  echo "$sha256  $path" | sha256sum --check --quiet
}

check_binary() {
  local missing newest
  missing=$(ldd "$1" | grep 'not found' || true)
  if [ -n "$missing" ]; then
    echo "$1: pustaka tidak ditemukan:" "$missing" >&2
    exit 1
  fi
  newest=$(objdump -T "$1" | { grep -o 'GLIBC_[0-9.]*' || true; } | cut -d_ -f2 | sort -V | tail -n 1)
  if [ "$(printf '%s\n' "$newest" "$max_glibc" | sort -V | tail -n 1)" != "$max_glibc" ]; then
    echo "$1: butuh glibc $newest, batasnya $max_glibc" >&2
    exit 1
  fi
}

check_binary "$program"
check_binary "$ffmpeg"

fetch https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage \
  ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0 "$work/appimagetool"
fetch https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64 \
  2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d "$work/runtime"
chmod +x "$work/appimagetool"

app=$work/AppDir
docs=$app/usr/share/doc/nusadisk
install -Dm755 "$program" "$app/usr/bin/nusadisk"
install -Dm755 "$ffmpeg" "$app/usr/bin/ffmpeg"
install -Dm644 "$ffmpeg_license" "$docs/FFMPEG-LICENSE.txt"
install -m644 "$repo"/{LICENSE-MIT,LICENSE-APACHE,THIRD_PARTY_NOTICES.md} "$docs/"
install -m644 "$repo/installer/appimage-runtime-licenses.txt" "$docs/APPIMAGE-RUNTIME-LICENSES.txt"
# LGPL-3 milik ffmpeg merujuk GPL-3; libfuse di runtime memakai LGPL-2.1.
for license in GPL-3 LGPL-2.1; do
  install -m644 "/usr/share/common-licenses/$license" "$docs/$license.txt"
done
install -m644 "$repo/assets/brand/nusadisk-256.png" "$app/$app_id.png"
ln -s usr/bin/nusadisk "$app/AppRun"
cat > "$app/$app_id.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=NusaDisk
Exec=nusadisk
Icon=$app_id
Terminal=false
Categories=Network;FileTransfer;
StartupWMClass=$app_id
X-AppImage-Version=$version
DESKTOP

mkdir -p "$out_dir"
output=$out_dir/NusaDisk-v$version-linux-x64.AppImage
# Diekstrak lebih dulu, karena mesin build belum tentu punya FUSE.
ARCH=x86_64 "$work/appimagetool" --appimage-extract-and-run --no-appstream \
  --runtime-file "$work/runtime" "$app" "$output"
chmod 755 "$output"
sha256sum "$output"
