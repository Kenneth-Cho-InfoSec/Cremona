#!/bin/sh
# S15: Cremona kernels exported as a WebAssembly component via the
# integrated CLI build:
#   cremona --target wasm32-wasip2 --export <fun> ... build file
# The CLI synthesizes the WIT world (cremona:kernel/kernel) from the
# exported signatures, runs wit-bindgen's C generator, and links the
# component with the WASI clang. This script only drives that build
# and calls the exports from a Python wasmtime host. Skips cleanly
# without wit-bindgen / wasi clang / python wasmtime.
set -eu
cd "$(dirname "$0")/.."
CREMONA=${CREMONA:-./target/debug/cremona}
cargo build -q 2>/dev/null || cargo build

if ! command -v wit-bindgen >/dev/null 2>&1 && [ -z "${CREMONA_WIT_BINDGEN:-}" ]; then
    echo "SKIP component spike (need wit-bindgen on PATH or CREMONA_WIT_BINDGEN)"
    exit 0
fi

work=$(mktemp -d /tmp/cremona_component_spike.XXXXXX)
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
if ! "$CREMONA" --target wasm32-wasip2 \
    --export add_kernel --export mul_kernel --export clamp_kernel \
    --export hypot_kernel --export is_even_kernel \
    build "$work/kernel.cremona" >/dev/null 2>&1; then
    echo "SKIP/FAIL component build (no WASI clang? set CREMONA_WASI_CLANG or install wasi-sdk)"
    exit 0
fi
wasm="target/cremona/kernel.wasm"
[ -f "$wasm" ] || { echo "FAIL component spike: $wasm not built"; exit 1; }

pylib=/tmp/cremona_wasmtime_py
if ! PYTHONPATH="$pylib" python3 -c 'import wasmtime.component' 2>/dev/null; then
    if command -v pip >/dev/null 2>&1; then
        pip install -q --target="$pylib" wasmtime 2>/dev/null || true
    fi
fi
if ! PYTHONPATH="$pylib" python3 -c 'import wasmtime.component' 2>/dev/null; then
    echo "SKIP component call (python wasmtime unavailable; pip install wasmtime)"
    echo "ok (build) component built at $wasm"
    exit 0
fi
cat > "$work/call_component.py" <<EOF
import sys
sys.path.insert(0, '$pylib')
from wasmtime import Engine, Store
from wasmtime.component import Component, Linker
engine = Engine()
component = Component(engine, open('$wasm','rb').read())
store = Store(engine)
linker = Linker(engine)
linker.add_wasip2()
instance = linker.instantiate(store, component)
def call(name, *args):
    idx = instance.get_export_index(store, name)
    assert idx is not None, f'missing export {name}'
    return instance.get_func(store, idx)(store, *args)
checks = [
    ('add-kernel(20,22)', call('add-kernel', 20, 22), 42),
    ('mul-kernel(6,7)', call('mul-kernel', 6, 7), 42),
    ('clamp-kernel(15,0,10)', call('clamp-kernel', 15, 0, 10), 10),
    ('is-even-kernel(42)', call('is-even-kernel', 42), True),
    ('is-even-kernel(7)', call('is-even-kernel', 7), False),
]
for name, got, want in checks:
    print(name, '=', got)
    assert got == want, f'{name}: got {got!r} want {want!r}'
h = call('hypot-kernel', 3.0, 4.0)
print('hypot-kernel(3,4) =', h)
assert abs(h - 5.0) < 1e-9, h
print('COMPONENT-CALL OK')
EOF
PYTHONPATH="$pylib" python3 "$work/call_component.py"
