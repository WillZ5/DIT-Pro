#!/usr/bin/env bash
# Build on the target Debian/Ubuntu architecture after running npm ci.
set -euo pipefail
cd "$(dirname "$0")/.."
base_version=$(node -p 'require("./package.json").version')
product=$(node -p 'require("./src-tauri/tauri.conf.json").productName')
export DIT_PRE_RELEASE=${DIT_PRE_RELEASE-}
version="$base_version${DIT_PRE_RELEASE:+-$DIT_PRE_RELEASE}"
deb_version="$base_version${DIT_PRE_RELEASE:+~$DIT_PRE_RELEASE}"
architecture=$(dpkg --print-architecture)
config=$(node -p 'JSON.stringify({version: process.argv[1]})' "$version")

npx --yes --package @tauri-apps/cli@2.10.1 tauri build --ci --bundles deb --config "$config"
package="${CARGO_TARGET_DIR:-target}/release/bundle/deb/${product}_${version}_${architecture}.deb"
test "$(dpkg-deb -f "$package" Version)" = "$version"
test "$(dpkg-deb -f "$package" Architecture)" = "$architecture"

mkdir -p output/linux
scratch=$(mktemp -d output/linux/.deb-build.XXXXXXXX)
trap 'rm -rf -- "$scratch"' EXIT
if [[ -n "$DIT_PRE_RELEASE" ]]; then
  # Debian sorts "~beta.1" before the final release, unlike "-beta.1".
  dpkg --compare-versions "$deb_version" lt "$base_version"
  dpkg-deb -R "$package" "$scratch/root"
  sed -i "s/^Version: .*/Version: $deb_version/" "$scratch/root/DEBIAN/control"
  dpkg-deb --build --root-owner-group "$scratch/root" "$scratch/package.deb"
else
  cp "$package" "$scratch/package.deb"
fi
test "$(dpkg-deb -f "$scratch/package.deb" Version)" = "$deb_version"
test "$(dpkg-deb -f "$scratch/package.deb" Architecture)" = "$architecture"
output="output/linux/DIT.Pro_${version}_${architecture}.deb"
mv "$scratch/package.deb" "$output"
printf '%s\n' "$output"
