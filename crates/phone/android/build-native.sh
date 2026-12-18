#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../../.."
ndk=${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-}}
: "${ndk:?Set ANDROID_NDK_HOME to the Android NDK directory}"
target=aarch64-linux-android
out=${CARGO_TARGET_DIR:-$PWD/target}
case $(uname -s) in
  Darwin) host=darwin-x86_64 ;;
  Linux) host=linux-x86_64 ;;
  *) echo 'Use Linux or macOS to build HiPhi DJ for Android' >&2; exit 2 ;;
esac
tools=$ndk/toolchains/llvm/prebuilt/$host
if [[ $(uname -sm) == 'Linux aarch64' ]]; then
  # Google ships only x86_64 Linux tools. Use native clang/lld with the same
  # Bionic sysroot, compiler runtime and API level, not host libraries.
  resource=("$tools"/lib/clang/*)
  mkdir -p "$out/android-tools"
  cc=$out/android-tools/hiphi-clang
  # Use only the host compiler's intrinsic headers. A second clang/stdint.h
  # shadows Bionic's stdint.h when the first uses #include_next.
  printf '#!/usr/bin/env bash\nexec clang --target=%q --sysroot=%q -resource-dir=%q -nobuiltininc -isystem %q -fuse-ld=lld -Wno-unused-command-line-argument "$@"\n' \
    "${target}26" "$tools/sysroot" "${resource[0]}" "$(clang -print-resource-dir)/include" > "$cc"
  chmod +x "$cc"
  ar=llvm-ar
else
  cc=$tools/bin/${target}26-clang
  ar=$tools/bin/llvm-ar
fi
export CC_aarch64_linux_android=$cc AR_aarch64_linux_android=$ar
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$cc
export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS='-C link-arg=-Wl,-z,max-page-size=16384'
profile=${1:-release}
case $profile in
  debug) flags=() ;;
  release) flags=(--release) ;;
  *) echo 'Expected debug or release' >&2; exit 2 ;;
esac
cargo build --locked --target-dir "$out" -p uhc-phone --target "$target" "${flags[@]}"
dest=${2:-$out/android-jni}/arm64-v8a
mkdir -p "$dest"
install -m755 "$out/$target/$profile/libuhc_phone.so" "$dest/libuhc_phone.so"
