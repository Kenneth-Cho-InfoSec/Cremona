#!/bin/sh
# S16 spike: Cremona par_* kernels on real threads.
# Builds par_deterministic for wasm32-wasip1-threads through the CLI
# (pthread codegen branch + shared-memory link), then runs it under
# the custom thread-spawn host (scripts/wasm_thread_host.py; the
# wasmtime CLI has no such host) and diffs against the native oracle.
# Skips cleanly without a WASI clang / python wasmtime.
set -eu
cd "$(dirname "$0")/.."
CREMONA=${CREMONA:-./target/debug/cremona}
cargo build -q 2>/dev/null || cargo build

CLANG=${CREMONA_WASI_CLANG:-}
[ -n "$CLANG" ] || [ ! -x "$HOME/wasi-sdk/bin/clang" ] || CLANG="$HOME/wasi-sdk/bin/clang"
[ -n "$CLANG" ] || CLANG=$(command -v clang || true)
if [ -z "$CLANG" ]; then
    echo "SKIP thread spike (no wasi clang)"
    exit 0
fi

pylib=/tmp/cremona_wasmtime_py
if ! PYTHONPATH="$pylib" python3 -c 'import wasmtime' 2>/dev/null; then
    if command -v pip >/dev/null 2>&1; then
        pip install -q --target="$pylib" wasmtime 2>/dev/null || true
    fi
fi
PYTHONPATH="$pylib" python3 -c 'import wasmtime' 2>/dev/null || {
    echo "SKIP thread spike (python wasmtime unavailable; pip install wasmtime)"
    exit 0
}

fixture=cremona-tests/compile-pass/par_deterministic.cremona
if ! "$CREMONA" --target wasm32-wasip1-threads build "$fixture" >/dev/null 2>&1; then
    echo "FAIL thread spike: CLI threads build failed"
    exit 1
fi
grep -q "pthread_create" target/cremona/par_deterministic.c || {
    echo "FAIL thread spike: no pthread_create in threads C"
    exit 1
}
PYTHONPATH="$pylib" timeout 60 python3 scripts/wasm_thread_host.py \
    target/cremona/par_deterministic.wasm > /tmp/cremona_thread_spike.out 2>&1 || true
grep -v "THREAD-HOST OK" /tmp/cremona_thread_spike.out | grep -v "^host:" \
    > /tmp/cremona_thread_spike.prog.out || true
if grep -q "THREAD-HOST OK" /tmp/cremona_thread_spike.out \
    && diff -q /tmp/cremona_thread_spike.prog.out \
        cremona-tests/compile-pass/par_deterministic.cremona.stdout >/dev/null; then
    echo "ok (run) wasip1-threads par kernels via custom thread-spawn host"
else
    echo "FAIL thread spike output:"
    cat /tmp/cremona_thread_spike.out
    exit 1
fi
