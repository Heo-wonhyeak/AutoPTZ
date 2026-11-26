#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
export MACOSX_DEPLOYMENT_TARGET=12.0
cargo build --release --locked --bin autoptz
bundle=${1:-'target/Auto PTZ.app'}
mkdir -p "$bundle/Contents/MacOS"
mkdir -p "$bundle/Contents/Resources"
install -m 0644 crates/gimbal/src/ble/LICENSE-MIT "$bundle/Contents/Resources/Ronin-BLE-LICENSE.txt"
install -m 0755 "${CARGO_TARGET_DIR:-target}/release/autoptz" "$bundle/Contents/MacOS/autoptz"
install -m 0644 macos/Info.plist "$bundle/Contents/Info.plist"
plutil -lint "$bundle/Contents/Info.plist"
codesign --force --sign - "$bundle"
codesign --verify --strict "$bundle"
(cd "$bundle" && pwd)
