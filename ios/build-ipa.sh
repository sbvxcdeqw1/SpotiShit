#!/bin/bash
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd)"
sdk="$(xcrun --sdk iphoneos --show-sdk-path)"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT

app="$work/Payload/SpotiShit.app"
mkdir -p "$app"
rustup target add aarch64-apple-ios
SDKROOT="$sdk" IPHONEOS_DEPLOYMENT_TARGET=17.0 \
    cargo build --manifest-path "$root/../Cargo.toml" --locked --release \
    -p spotishit-ios-engine --target aarch64-apple-ios --target-dir "$work/cargo"
cp "$root/Info.plist" "$app/Info.plist"
/usr/libexec/PlistBuddy -c 'Set :CFBundleIdentifier io.github.sbvxcdeqw1.spotishit' "$app/Info.plist"
plutil -lint "$app/Info.plist"
xcrun --sdk iphoneos swiftc \
    -sdk "$sdk" -target arm64-apple-ios17.0 -swift-version 5 \
    -module-name SpotiShit -parse-as-library -O -Xlinker -no_adhoc_codesign \
    -import-objc-header "$root/engine/Bridge.h" \
    -L "$work/cargo/aarch64-apple-ios/release" -lspotishit_ios_engine -lresolv \
    -framework AudioToolbox -framework CoreAudio -framework Security -framework SystemConfiguration \
    "$root"/Sources/*.swift -o "$app/SpotiShit"

test "$(xcrun lipo -archs "$app/SpotiShit")" = arm64
xcrun vtool -show-build "$app/SpotiShit" | grep -E 'platform[[:space:]]+IOS$'
test -z "$(xcrun otool -l "$app/SpotiShit" | grep LC_CODE_SIGNATURE)"
(cd "$work" && zip -qry SpotiShit-iOS-unsigned.ipa Payload)
unzip -tq "$work/SpotiShit-iOS-unsigned.ipa"
mv "$work/SpotiShit-iOS-unsigned.ipa" "$root/SpotiShit-iOS-unsigned.ipa"
