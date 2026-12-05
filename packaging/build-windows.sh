#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

export PATH="$HOME/.cargo/bin:$PATH"
# A user-local LLVM installation is also supported on WSL without system packages.
toolchain="${LOGSEARCH_TOOLCHAIN:-${XDG_DATA_HOME:-$HOME/.local/share}/logsearch-toolchain}"
if [[ -d "$toolchain/bin" ]]; then
  export PATH="$toolchain/bin:$PATH"
fi
if [[ -d "$toolchain/llvm18/usr/lib/llvm-18/bin" ]]; then
  export PATH="$toolchain/llvm18/usr/lib/llvm-18/bin:$PATH"
  export LD_LIBRARY_PATH="$toolchain/llvm18/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
fi
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/logsearch-desktop/target}"
export XWIN_ARCH=x86_64
export XWIN_CACHE_DIR="${XWIN_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/cargo-xwin}"
export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS='-C target-feature=+crt-static'
target=x86_64-pc-windows-msvc
cargo xwin build --locked --release --target "$target" --manifest-path src-tauri/Cargo.toml --bin logsearch-desktop

mkdir -p dist
stage=$(mktemp "$PWD/dist/.logsearch-XXXXXXXX.exe")
trap 'rm -f -- "$stage"' EXIT
cp -- "$CARGO_TARGET_DIR/$target/release/logsearch-desktop.exe" "$stage"
mv -f -- "$stage" "$PWD/dist/日志检索工具.exe"
echo '已生成 dist/日志检索工具.exe'
