#!/usr/bin/env bash
set -euo pipefail

root="release/${TAG:?}"
mkdir -p "$root"
stage=$(mktemp -d "$root/.package.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT

for platform in linux windows; do
  dir="$stage/bilistream_$platform"
  mkdir -p "$dir/assets/icons" "$dir/webui" "$dir/docs/images"
  cp README.md README.zh_CN.md LICENSE "$dir/"
  cp assets/icons/icon.png assets/icons/icon.svg "$dir/assets/icons/"
  cp -R webui/dist webui/public-dist "$dir/webui/"
  cp docs/index.md docs/first-run.md docs/dependencies.md docs/dependencies.zh_CN.md \
    docs/remote-access.md docs/remote-access.zh_CN.md docs/build.md docs/build.zh_CN.md \
    docs/advanced-settings.md docs/advanced-settings.zh_CN.md docs/niconico-session.md \
    docs/public-status.md docs/websub-tunnel.md docs/youtube-discovery.md "$dir/docs/"
  for image in area-picker cluster-membership data-backup holodex-favorites \
    niconico-session panel-password-settings panel-password-wizard public-status \
    screenshot_of_webui settings setup youtube-cookies; do
    cp "docs/images/$image.png" "$dir/docs/images/"
  done
done

install -m 755 bins/bin-linux/bilistream bins/bin-linux/bilistream-tauri "$stage/bilistream_linux/"
cp bins/bin-windows/bilistream.exe bins/bin-windows/bilistream-tauri.exe \
  bins/bin-windows/WebView2Loader.dll "$stage/bilistream_windows/"
(
  cd "$stage"
  tar -czf bilistream_linux.tar.gz bilistream_linux
  zip -qr bilistream_windows.zip bilistream_windows
  sha256sum bilistream_linux.tar.gz bilistream_windows.zip > SHA256SUMS
  mv bilistream_linux.tar.gz bilistream_windows.zip SHA256SUMS ../
)
