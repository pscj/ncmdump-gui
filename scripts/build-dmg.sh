#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "DMG 只能在 macOS 上构建" >&2
  exit 1
fi

npm run tauri build -- --bundles app

version=$(node -p "require('./package.json').version")
arch=$(uname -m)
if [[ "$arch" == "arm64" ]]; then
  arch=aarch64
fi

bundle_dir=src-tauri/target/release/bundle
app_name='ncmdump-gui.app'
dmg_path="$bundle_dir/dmg/ncmdump-gui_${version}_${arch}.dmg"
stage=$(mktemp -d "${TMPDIR:-/tmp}/ncmdump-gui-dmg.XXXXXX")
trap 'rm -rf "$stage"' EXIT

ditto "$bundle_dir/macos/$app_name" "$stage/$app_name"
ln -s /Applications "$stage/Applications"
mkdir -p "$bundle_dir/dmg"

hdiutil create -volname 'ncmdump-gui' -srcfolder "$stage" -fs HFS+ -format UDZO -ov "$dmg_path"
hdiutil verify "$dmg_path"
echo "DMG 已生成：$dmg_path"
