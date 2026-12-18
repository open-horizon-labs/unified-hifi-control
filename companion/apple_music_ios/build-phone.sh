#!/bin/bash
set -euo pipefail
cd "$SRCROOT/../../.."
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
# Xcode exports the phone SDK even to build scripts compiling host-side proc macros.
unset SDKROOT CC CXX LD AR CFLAGS CXXFLAGS LDFLAGS
profile=debug
options=()
if [[ "$CONFIGURATION" == Release ]]; then
    profile=release
    options+=(--release)
fi
archives=()
for arch in $ARCHS; do
    case "$PLATFORM_NAME-$arch" in
        iphoneos-arm64) target=aarch64-apple-ios ;;
        iphonesimulator-arm64) target=aarch64-apple-ios-sim ;;
        iphonesimulator-x86_64) target=x86_64-apple-ios ;;
        *) echo "error: Unsupported platform: $PLATFORM_NAME-$arch"; exit 1 ;;
    esac
    cargo build --locked -p uhc-phone --target "$target" ${options[@]+"${options[@]}"}
    archives+=("$CARGO_TARGET_DIR/$target/$profile/libuhc_phone.a")
done
xcrun lipo -create "${archives[@]}" -output "$BUILT_PRODUCTS_DIR/libuhc_phone.a"
