#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
cd "$ROOT"
mkdir -p dist .zigwrap

cat > .zigwrap/cc-armv7 <<'PY'
#!/usr/bin/env python3
import os, sys
args = [a for a in sys.argv[1:] if not a.startswith("--target=")]
os.execvp("zig", ["zig", "cc", "-target", "arm-linux-musleabihf"] + args)
PY
cat > .zigwrap/cc-arm64 <<'PY'
#!/usr/bin/env python3
import os, sys
args = [a for a in sys.argv[1:] if not a.startswith("--target=")]
os.execvp("zig", ["zig", "cc", "-target", "aarch64-linux-musl"] + args)
PY
cat > .zigwrap/ar <<'SH'
#!/bin/sh
exec zig ar "$@"
SH
chmod +x .zigwrap/cc-armv7 .zigwrap/cc-arm64 .zigwrap/ar

build_arch() {
  local arch="$1"
  local target="$2"
  local cc_wrap="$3"
  local target_env="${target//-/_}"

  echo "=== Building $arch ($target) ==="
  env \
    "CC_${target_env}=${cc_wrap}" \
    "AR_${target_env}=${ROOT}/.zigwrap/ar" \
    "CARGO_TARGET_${target_env^^}_LINKER=rust-lld" \
    RUSTFLAGS="-C linker-flavor=ld.lld -C panic=abort" \
    cargo build --release --target "$target"

  local bin="target/${target}/release/plugin"
  file "$bin"
  ls -lh "$bin"

  local stage="${ROOT}/dist/stage-${arch}"
  rm -rf "$stage"
  mkdir -p "$stage"
  cp "$bin" "$stage/plugin"
  chmod 0755 "$stage/plugin"
  python3 - "$ROOT/plugin.json" "$stage/plugin.json" "$arch" <<'PY'
import json, sys
with open(sys.argv[1], "r", encoding="utf-8") as f:
    m = json.load(f)
m["arch"] = sys.argv[3]
with open(sys.argv[2], "w", encoding="utf-8") as f:
    json.dump(m, f, ensure_ascii=False, indent=2)
    f.write("\n")
PY
  local zip_path="${ROOT}/dist/jarvis-plugin-${arch}.zip"
  rm -f "$zip_path"
  (cd "$stage" && zip -9 -q "$zip_path" plugin plugin.json)
  rm -rf "$stage"
  echo "Packed: $zip_path ($(du -h "$zip_path" | cut -f1))"
}

TARGET_ARG="${1:-all}"
case "$TARGET_ARG" in
  armv7) build_arch armv7 armv7-unknown-linux-musleabihf "${ROOT}/.zigwrap/cc-armv7" ;;
  arm64) build_arch arm64 aarch64-unknown-linux-musl "${ROOT}/.zigwrap/cc-arm64" ;;
  all)
    build_arch armv7 armv7-unknown-linux-musleabihf "${ROOT}/.zigwrap/cc-armv7"
    build_arch arm64 aarch64-unknown-linux-musl "${ROOT}/.zigwrap/cc-arm64"
    ;;
  *)
    echo "Usage: $0 [armv7|arm64|all]" >&2
    exit 1
    ;;
esac

(cd dist && sha256sum jarvis-plugin-*.zip > SHA256SUMS)
cat dist/SHA256SUMS
