# Building

## Toolchain

Tested environment:

- Android NDK r30
- Android API 35
- Rust with `aarch64-linux-android`
- CMake + Ninja
- ADB
- OpenSSL with Ed25519 `pkeyutl -rawin`

## FOD shim

```bash
cd ~/android/rodin-oplus-fp-compat
cmake --build native/build -j"$(nproc)"
file native/build/librodin_fp_compat.so
sha256sum native/build/librodin_fp_compat.so
```

Expected: ARM aarch64 shared object for Android 35.

## AOD daemon

Do not deploy a host x86_64 WSL build.

```bash
cd ~/Downloads/nees-rodin-aodd

NDK="$HOME/Android/Sdk/ndk/30.0.16248370"
LINKER="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android35-clang"

export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$LINKER"
export CC_aarch64_linux_android="$LINKER"
export CXX_aarch64_linux_android="${LINKER%-clang}-clang++"
export AR_aarch64_linux_android="$(dirname "$LINKER")/llvm-ar"

cargo build --release --target aarch64-linux-android

file target/aarch64-linux-android/release/nees-rodin-aodd
sha256sum target/aarch64-linux-android/release/nees-rodin-aodd
```

Expected: ARM aarch64 PIE using `/system/bin/linker64`.

From this repository, prefer `./scripts/build_aod.sh`, which also runs the host
tests. Cargo builds the SystemUI hook from `fod/aod_hook/libnees_aod_hook.cpp`,
embeds that fresh shared object, and builds the injector archive in `OUT_DIR`.
No prebuilt `libnees_inject.a` is required. The hook links its C++ runtime
statically so SystemUI does not need an additional `libc++_shared.so` payload.

## Signing order

```text
finalize source
-> build AOD + FOD
-> calculate hashes
-> construct NEES4 manifest
-> sign manifest
-> update ro.nees.aod.auth
-> install matched pair
-> verify before reboot
```

Any binary change invalidates the old signature.
