#!/bin/zsh
set -euo pipefail

source_dir="${0:A:h}"
destination="${1:-$HOME/Applications/Routebench.app}"
staging="$(mktemp -d "${TMPDIR:-/tmp}/routebench-build.XXXXXX")"
trap 'rm -r -- "$staging"' EXIT
bundle="$staging/Routebench.app"
project_dir="$source_dir/.."

if [[ -e "$destination" ]]; then
    bundle_id="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$destination/Contents/Info.plist" 2>/dev/null || true)"
    if [[ "$bundle_id" != "local.routebench.mac" ]]; then
        print -u2 "目标已经存在：$destination"
        exit 1
    fi
fi

mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources"
cp "$source_dir/Info.plist" "$bundle/Contents/"
cp "$source_dir/AppIcon.icns" "$bundle/Contents/Resources/"
cp "$project_dir/assets/OFL.txt" "$bundle/Contents/Resources/Font-License.txt"
MACOSX_DEPLOYMENT_TARGET=14.0 cargo build --release --locked \
    --manifest-path "$project_dir/Cargo.toml" --target-dir "$project_dir/target"
cp "$project_dir/target/release/routebench" "$bundle/Contents/MacOS/Routebench"
/usr/bin/codesign --force --sign - "$bundle"
mkdir -p "$(dirname "$destination")"
/usr/bin/ditto "$bundle" "$destination"
/usr/bin/codesign --verify --strict "$destination"
print -r -- "$destination"
