#!/bin/sh
set -eu
project=$(CDPATH= cd "$(dirname "$0")/.." && pwd -P)
export MACOSX_DEPLOYMENT_TARGET=12.0
usage() {
    cat <<'EOF'
사용법
  package-macos.sh [새 출력.app]
  package-macos.sh [새 출력.app] --sony-sdk 원본 --release-manifest 배포기록.json
  package-macos.sh [새 TEST.app] --test-sdk 시험원본 --min-macos 버전 --notice 압축내고지 [--notice ...]
출력 및 입력 파일의 상대 경로는 호출 디렉터리 기준입니다. --notice는 압축 내부 경로입니다.
EOF
}
case "${1:-}" in
    -h|--help) usage; exit 0 ;;
esac
output=
case "${1:-}" in
    -*) ;;
    ?*) output=$1; shift ;;
esac
case "${1:-}" in
    '') edition='캡처용 (Sony 미포함)' ;;
    --sony-sdk) edition='Wi-Fi 내장' ;;
    --test-sdk) edition='TEST 시험용 · 운영 배포 금지' ;;
    *) usage >&2; exit 2 ;;
esac
output=${output:-"$project/target/Auto PTZ $edition.app"}
if [ "${1:-}" = --test-sdk ]; then
    case "$(basename "$output")" in
        *TEST*) ;;
        *) echo '시험용 앱 파일명에는 TEST가 필요합니다.' >&2; exit 2 ;;
    esac
fi
case "$output" in
    *.app) ;;
    *) echo '출력 이름은 .app으로 끝나야 합니다.' >&2; exit 2 ;;
esac
if [ -e "$output" ] || [ -L "$output" ]; then
    echo "기존 출력이 있습니다. 새 앱 경로를 지정하세요: $output" >&2
    exit 1
fi
parent=$(dirname "$output")
mkdir -p "$parent"
parent=$(cd "$parent" && pwd -P)
stage=$(mktemp -d "$parent/.autoptz-package.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
trap 'exit 1' HUP INT TERM
bundle="$stage/Auto PTZ.app"
contents="$bundle/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources"
install -m 0644 "$project/macos/Info.plist" "$contents/Info.plist"
plutil -replace CFBundleDisplayName -string "Auto PTZ · $edition" "$contents/Info.plist"
if [ "$#" -gt 0 ]; then
    python3 "$project/crates/video/sony/install.py" bundle "$contents" "$@"
    MACOSX_DEPLOYMENT_TARGET=$(/usr/libexec/PlistBuddy -c 'Print :LSMinimumSystemVersion' "$contents/Info.plist")
fi
target=${CARGO_TARGET_DIR:-"$project/target"}
case "$target" in /*) ;; *) target="$PWD/$target" ;; esac
(cd "$project" && cargo build --target-dir "$target" --release --locked --bin autoptz)
install -m 0755 "$target/release/autoptz" "$contents/MacOS/autoptz"
install -m 0644 "$project/crates/gimbal/src/ble/LICENSE-MIT" "$contents/Resources/Ronin-BLE-LICENSE.txt"
plutil -lint "$contents/Info.plist"
codesign --force --sign - "$bundle"
if [ "$#" -gt 0 ]; then
    lipo "$contents/MacOS/autoptz" -verify_arch arm64
    mkdir "$stage/empty home"
    env -i HOME="$stage/empty home" CFFIXED_USER_HOME="$stage/empty home" PATH=/usr/bin:/bin \
        "$contents/MacOS/autoptz-sony" --check-bundled-runtime
fi
codesign --verify --deep --strict "$bundle"
# rename(2) also refuses a nonempty bundle published concurrently.
python3 -c 'import os, sys; os.rename(sys.argv[1], sys.argv[2])' "$bundle" "$output"
echo "$edition · $output"
