#!/usr/bin/env bash
# Build driver for the AC3 Play MPC Live III (Gen2) / Live II (Gen1) port.
#   ./build.sh test     Rust engine (host arch) + proof tests + tools/test_port.sh
#   ./build.sh device   both ARM slices (manual gcc link, build_port.sh's
#                       exact commands — docker is unavailable in this VM)
#   ./build.sh package  device + release.py packages for both slices
#   ./build.sh all      test, then device
set -euo pipefail
cd "$(dirname "$0")"
export MPC_VST="${MPC_VST:-$HOME/workspace/open-mpc-restored/mpc-vst-plugins}"
source ~/workspace/masterplan-clone/rust/env.sh
export RUSTUP_TOOLCHAIN=stable

phase_art() {
  python3 tools/make_art.py
  python3 tools/make_fixtures.py
}

phase_test() {
  cargo build --release --offline -p ac3play-engine
  mkdir -p vst/native
  cp target/release/libac3play_engine.a vst/native/
  cargo test --release --offline -p ac3play-engine -- --test-threads=1
  # Library fixture in the on-device layout (dir of the host_test binary
  # + MODULE_SUBDIR "engine"): engine/Library/<demo library>.
  mkdir -p vst/build/engine
  rm -rf vst/build/engine/Library
  cp -rl Library vst/build/engine/Library
  "$MPC_VST/tools/test_port.sh" vst/vst.json
}

gen_skin() {
  # params.h, the skin and the plugin-list entry (artwork renderer is
  # tools/html_art.py on the host — no docker needed for the skin).
  python3 "$MPC_VST/tools/gen_vst.py" vst/vst.json
}

link_so() { # $1 = gcc triplet prefix, $2 = target dir ("" or "aarch64"), $3 = extra cflags var name
  local cc="$1" outdir="vst/build${2:+/$2}"
  mkdir -p "$outdir"
  eval "$(python3 "$MPC_VST/tools/gen_vst.py" vst/vst.json --shell)"
  "$cc" -O2 -Wall -Wextra -Wno-unused-parameter -fPIC -shared -fvisibility=hidden -std=gnu11 \
    $CFLAGS ${!3:-} -Ivst/build -I"$MPC_VST/wrapper" \
    vst/src/ac3play_engine.c "$MPC_VST/wrapper/vst2_wrap.c" \
    vst/native/libac3play_engine.a $LIBS -lpthread -ldl -Wl,--no-undefined \
    -o "$outdir/ac3play.so"
  "${cc%gcc}strip" "$outdir/ac3play.so"
  echo "glibc ceiling $outdir: $(readelf -V "$outdir/ac3play.so" | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1)"
}

phase_device64() {
  cargo build --release --offline -p ac3play-engine --target aarch64-unknown-linux-gnu
  cp target/aarch64-unknown-linux-gnu/release/libac3play_engine.a vst/native/
  gen_skin
  link_so aarch64-linux-gnu-gcc aarch64 CFLAGS_A64
}

link_so32_zig() {
  # zig cc caps the armv7 slice at glibc 2.31 so it also loads on MPC OS 2.x
  # (glibc 2.32); the Ubuntu noble cross gcc stamps 2.39 from its sysroot.
  eval "$(python3 "$MPC_VST/tools/gen_vst.py" vst/vst.json --shell)"
  "$HOME/workspace/tools-bin/zig/zig" cc -target arm-linux-gnueabihf.2.31 \
    -O2 -Wall -Wextra -Wno-unused-parameter -fPIC -shared -fvisibility=hidden -std=gnu11 \
    $CFLAGS $CFLAGS_ARM -Ivst/build -I"$MPC_VST/wrapper" \
    vst/src/ac3play_engine.c "$MPC_VST/wrapper/vst2_wrap.c" \
    vst/native/libac3play_engine.a $LIBS -lpthread -ldl -lunwind -Wl,--no-undefined \
    -o vst/build/ac3play.so
  arm-linux-gnueabihf-strip vst/build/ac3play.so
  echo "glibc ceiling vst/build: $(readelf -V vst/build/ac3play.so | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1)"
}

phase_device32() {
  cargo build --release --offline -p ac3play-engine --target armv7-unknown-linux-gnueabihf
  cp target/armv7-unknown-linux-gnueabihf/release/libac3play_engine.a vst/native/
  link_so32_zig
  # restore the aarch64 engine archive for any later phase
  cp target/aarch64-unknown-linux-gnu/release/libac3play_engine.a vst/native/ 2>/dev/null || true
}

phase_package() {
  mkdir -p "$PWD/.tmp-release"
  export TMPDIR="$PWD/.tmp-release"
  phase_art
  phase_device64
  phase_device32
  local skin="vst/build/skin/AC3 Technologies - VST - AC3 Play"
  cp vst/LICENSE.txt "$skin/LICENSE.txt"
  cp README.md MANUAL.md "$skin/"
  python3 - "$skin" <<'PYEOF'
import sys
from PIL import Image
p = sys.argv[1] + "/Plugin Skins/browser_images/soundsmode.png"
im = Image.open(p)
assert im.size == (270, 110), f"browser thumbnail is {im.size}, want (270, 110)"
print("browser thumbnail OK", im.size)
PYEOF
  python3 "$MPC_VST/tools/release.py" \
    --so vst/build/aarch64/ac3play.so \
    --skin "$skin" \
    --entry vst/build/pluginlist-entry.xml \
    --version 1.0.0 \
    --extra Library:engine/Library \
    --repo kuhlenbergtv/ac3-play-mpc \
    --license Proprietary \
    --about "AC3 Play (AC3 Technologies) - multi-format instrument player for MPC: browse device storage and play SFZ and Decent Sampler instruments in place, under a 256 MB RAM cap with per-instrument missing-sample reporting. Original AC3 DSP throughout." \
    -o dist
  python3 "$MPC_VST/tools/folder_zip.py" dist/AC3-Play-1.0.0-mpc-aarch64.zip dist/AC3-Play-1.0.0-folder.zip
  python3 "$MPC_VST/tools/catalog_check.py" dist/AC3-Play-1.0.0-mpc-aarch64.zip || true
  python3 "$MPC_VST/tools/release.py" \
    --so vst/build/ac3play.so \
    --skin "$skin" \
    --entry vst/build/pluginlist-entry.xml \
    --version 1.0.0 \
    --extra Library:engine/Library \
    --repo kuhlenbergtv/ac3-play-mpc \
    --license Proprietary \
    --about "AC3 Play (AC3 Technologies) - multi-format instrument player for MPC: browse device storage and play SFZ and Decent Sampler instruments in place, under a 256 MB RAM cap with per-instrument missing-sample reporting. Original AC3 DSP throughout." \
    -o dist
  python3 "$MPC_VST/tools/folder_zip.py" dist/AC3-Play-1.0.0-mpc-armv7.zip dist/AC3-Play-1.0.0-live2-folder.zip
  python3 "$MPC_VST/tools/catalog_check.py" dist/AC3-Play-1.0.0-mpc-armv7.zip || true
  ls -la dist/
}

case "${1:-all}" in
  art) phase_art ;;
  test) phase_art; phase_test ;;
  device) phase_art; phase_device64; phase_device32 ;;
  package) phase_package ;;
  all) phase_art; phase_test; phase_device64; phase_device32 ;;
  *) echo "usage: $0 [art|test|device|package|all]" >&2; exit 2 ;;
esac
