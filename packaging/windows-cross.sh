#!/bin/sh
# Build on macOS with LLVM-MinGW and the precompiled shaders from the same GPUI release.
set -eu
cd "$(dirname "$0")/.."
: "${GPUI_SHADERS_DIR:?Set GPUI_SHADERS_DIR to the directory with the GPUI .cso files}"
export GPUI_SHADERS_DIR=$(cd "$GPUI_SHADERS_DIR" && pwd)
for module in quad opaque_quad shadow path_tile underline monochrome_sprite subpixel_sprite polychrome_sprite; do
    for stage in vs ps; do
        file="$GPUI_SHADERS_DIR/${module}_$stage.cso"
        test "$(head -c 4 "$file")" = DXBC || { echo "Invalid shader: $file" >&2; exit 1; }
    done
done
export CC_x86_64_pc_windows_gnullvm=x86_64-w64-mingw32-clang
export CXX_x86_64_pc_windows_gnullvm=x86_64-w64-mingw32-clang++
export AR_x86_64_pc_windows_gnullvm=llvm-ar
export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER=x86_64-w64-mingw32-clang
export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_RUSTFLAGS="-C link-arg=-static -C strip=symbols"
export CARGO_TARGET_DIR="$PWD/target/win-release"
export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
target=x86_64-pc-windows-gnullvm
CLIPNEO_PUBLIC_BUILD=1 cargo build --release --locked --target "$target" --bin clipneo
mkdir -p dist/ClipNeo-0.7.12
cp "$CARGO_TARGET_DIR/$target/release/clipneo.exe" dist/ClipNeo-0.7.12/ClipNeo.exe
cp src/panel/files/LICENSE dist/ClipNeo-0.7.12/file-icons-LICENSE.txt
