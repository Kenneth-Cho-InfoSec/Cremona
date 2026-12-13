#!/bin/sh
# S13 spike: Cremona kernels called from JavaScript.
# Kernels are exported with the real `--export` codegen flag (stable
# `cremona_export_<fun>` C wrappers), compiled as a wasip1 reactor,
# instantiated under Node's WASI, and called from JS. Skips cleanly
# without node/wasi clang.
set -eu
cd "$(dirname "$0")/.."
CREMONA=${CREMONA:-./target/debug/cremona}
cargo build -q 2>/dev/null || cargo build

CLANG=${CREMONA_WASI_CLANG:-}
[ -n "$CLANG" ] || [ ! -x "$HOME/wasi-sdk/bin/clang" ] || CLANG="$HOME/wasi-sdk/bin/clang"
[ -n "$CLANG" ] || CLANG=$(command -v clang || true)
if ! command -v node >/dev/null 2>&1 || [ -z "$CLANG" ]; then
    echo "SKIP browser spike (need node + wasi clang)"
    exit 0
fi
SYSROOT=$(dirname "$(dirname "$CLANG")")/share/wasi-sysroot
[ -d "$SYSROOT" ] || SYSROOT=""

work=$(mktemp -d /tmp/cremona_browser_spike.XXXXXX)
cat > "$work/kernel.cremona" <<'EOF'
pub fun add_kernel(a: Int64, b: Int64): Int64 { return a + b; }
pub fun mul_kernel(a: Int64, b: Int64): Int64 { return a * b; }
pub fun clamp_kernel(v: Int64, lo: Int64, hi: Int64): Int64 {
    if (v < lo) { return lo; }
    if (v > hi) { return hi; }
    return v;
}
pub fun hypot_kernel(a: Float64, b: Float64): Float64 { return sqrt(a * a + b * b); }
pub fun is_even_kernel(v: Int64): Bool { return v % 2 == 0; }
fun main() { println(add_kernel(20, 22)); }
EOF
"$CREMONA" --target wasm32-wasi \
    --export add_kernel --export mul_kernel --export clamp_kernel \
    --export hypot_kernel --export is_even_kernel \
    build "$work/kernel.cremona" >/dev/null 2>&1 || true
c="target/cremona/kernel.c"
for s in cremona_export_add_kernel cremona_export_mul_kernel \
         cremona_export_clamp_kernel cremona_export_hypot_kernel \
         cremona_export_is_even_kernel; do
    grep -q "$s" "$c" || { echo "FAIL browser spike: $s missing from generated C (sed-free --export)"; exit 1; }
done
# shellcheck disable=SC2086
"$CLANG" --target=wasm32-wasip1 ${SYSROOT:+--sysroot="$SYSROOT"} -std=c11 -DCREMONA_WASM=1 -O2 \
    -Wl,--gc-sections \
    -Wl,--export=cremona_export_add_kernel \
    -Wl,--export=cremona_export_mul_kernel \
    -Wl,--export=cremona_export_clamp_kernel \
    -Wl,--export=cremona_export_hypot_kernel \
    -Wl,--export=cremona_export_is_even_kernel \
    -mexec-model=reactor \
    "$c" -o "$work/kernel_reactor.wasm"

cat > "$work/js_call.mjs" <<EOF
import { readFileSync } from 'fs';
import { WASI } from 'wasi';
const wasi = new WASI({ version: 'preview1', args: [], env: {} });
const bytes = readFileSync('$work/kernel_reactor.wasm');
const { instance } = await WebAssembly.instantiate(bytes, { wasi_snapshot_preview1: wasi.wasiImport });
if (instance.exports._initialize) instance.exports._initialize();
const e = instance.exports;
const checks = [
    ['add_kernel(20,22)', e.cremona_export_add_kernel(20n, 22n), 42n],
    ['mul_kernel(6,7)', e.cremona_export_mul_kernel(6n, 7n), 42n],
    ['clamp_kernel(15,0,10)', e.cremona_export_clamp_kernel(15n, 0n, 10n), 10n],
    ['is_even_kernel(42)', e.cremona_export_is_even_kernel(42n), 1],
    ['is_even_kernel(7)', e.cremona_export_is_even_kernel(7n), 0],
];
let ok = true;
for (const [name, got, want] of checks) {
    console.log(name, '=', String(got));
    if (got !== want) { ok = false; console.log('  MISMATCH want', String(want)); }
}
const h = e.cremona_export_hypot_kernel(3, 4);
console.log('hypot_kernel(3,4) =', h);
if (Math.abs(h - 5) > 1e-9) ok = false;
if (!ok) process.exit(1);
console.log('JS-CALL OK');
EOF
node --experimental-wasi-unstable-preview1 "$work/js_call.mjs" 2>/dev/null
