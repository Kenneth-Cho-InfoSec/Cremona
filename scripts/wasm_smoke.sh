#!/bin/sh
# Wasm smoke test: build pure-compute examples/fixtures for
# wasm32-wasi, verify generated C (no pthread/dlopen), run under
# wasmtime when the toolchain is present, and diff outputs against
# the native .stdout oracles (determinism check).
set -eu
cd "$(dirname "$0")/.."
CREMONA=${CREMONA:-./target/debug/cremona}
cargo build -q 2>/dev/null || cargo build

fail=0
check_c() {
    f=$1
    CREMONA_TARGET=wasm32-wasi "$CREMONA" build "$f" >/dev/null 2>&1 || true
    c="target/cremona/$(basename "$f" .cremona).c"
    if [ -f "$c" ]; then
        if grep -q "pthread_create" "$c"; then
            echo "FAIL $f: pthread_create in wasm C"; fail=1
        fi
        if command -v cc >/dev/null 2>&1; then
            if ! cc -std=c11 -DCREMONA_WASM=1 -fsyntax-only "$c" 2>/dev/null; then
                echo "FAIL $f: wasm-branch C does not syntax-compile"; fail=1
            else
                echo "ok (syntax) $f"
            fi
        fi
    fi
}

for f in examples/hello.cremona examples/functions.cremona \
         cremona-tests/compile-pass/mmap_view_basic.cremona \
         cremona-tests/compile-pass/par_deterministic.cremona; do
    check_c "$f"
done

# Gate probe: net must be rejected under the wasm target.
printf 'import std::net::tcp_connect;\nfun main() { match (tcp_connect("127.0.0.1".clone(), 9)) { Ok(s) -> println(s.fd), Err(e) -> println(e), } }\n' > /tmp/cremona_wasm_gate_probe.cremona
if CREMONA_TARGET=wasm32-wasi "$CREMONA" check /tmp/cremona_wasm_gate_probe.cremona 2>&1 | grep -q "E0801"; then
    echo "ok (gate) net_tcp_connect rejected on wasm"
else
    echo "FAIL gate: net_tcp_connect not rejected on wasm"; fail=1
fi

# Run mode: build + wasmtime + diff vs native oracles (determinism).
run_case() {
    f=$1; shift
    stem=$(basename "$f" .cremona)
    if ! "$CREMONA" --target wasm32-wasi build "$f" >/dev/null 2>&1; then
        echo "FAIL build $f"; fail=1; return
    fi
    wasmtime run "$@" "target/cremona/$stem.wasm" > "/tmp/cremona_wasm_${stem}.out" 2>/dev/null || true
    if diff -q "/tmp/cremona_wasm_${stem}.out" "$(dirname "$f")/$stem.cremona.stdout" >/dev/null 2>&1; then
        echo "ok (run+diff) $f"
    else
        echo "FAIL run $f: wasm output differs from native oracle"; fail=1
    fi
}

if command -v wasmtime >/dev/null 2>&1; then
    run_case examples/hello.cremona
    run_case cremona-tests/compile-pass/sha256_vectors.cremona
    run_case cremona-tests/compile-pass/analyser_fft.cremona
    run_case cremona-tests/compile-pass/biquad_basic.cremona
    run_case cremona-tests/compile-pass/par_deterministic.cremona
    run_case cremona-tests/compile-pass/mmap_view_basic.cremona --dir /tmp::/tmp
else
    echo "SKIP wasmtime runs (no wasmtime on PATH; install wasmtime to enable)"
fi

# --- wasip2 mode: sockets via wasi:sockets (S14) ---
# Wasmtime 48 denies sockets/DNS by default; both flags are required.
# The listen probe is self-contained (listen+connect+accept in one
# process) so it needs no external server.
if command -v wasmtime >/dev/null 2>&1 && { [ -x "$HOME/wasi-sdk/bin/clang" ] || command -v clang >/dev/null 2>&1; }; then
    cat > /tmp/cremona_wasip2_listen_probe.cremona <<'PROBE'
import std::net::tcp_listen;
import std::net::tcp_connect;
import std::net::tcp_accept;
import std::net::tcp_local_port;
import std::net::tcp_read;
import std::net::tcp_write;
fun main() {
    match (tcp_listen("127.0.0.1".clone(), 18124)) {
        Ok(l) -> {
            match (tcp_local_port(&l)) {
                Ok(p) -> println(p),
                Err(e) -> println(e),
            }
            match (tcp_connect("127.0.0.1".clone(), 18124)) {
                Ok(c) -> {
                    match (tcp_write(&c, "ping".clone())) {
                        Ok(n) -> println(n),
                        Err(e) -> println(e),
                    }
                    match (tcp_accept(&l)) {
                        Ok(s) -> {
                            match (tcp_read(&s, 64)) {
                                Ok(b) -> println(b),
                                Err(e) -> println(e),
                            }
                        },
                        Err(e) -> println(e),
                    }
                },
                Err(e) -> println(e),
            }
        },
        Err(e) -> println(e),
    }
}
PROBE
    # p1 must still reject net; p2 must accept and run it.
    if CREMONA_TARGET=wasm32-wasi "$CREMONA" check /tmp/cremona_wasip2_listen_probe.cremona 2>&1 | grep -q "E0801"; then
        echo "ok (gate) std.net rejected on wasip1"
    else
        echo "FAIL gate: std.net not rejected on wasip1"; fail=1
    fi
    if ! "$CREMONA" --target wasm32-wasip2 build /tmp/cremona_wasip2_listen_probe.cremona >/dev/null 2>&1; then
        echo "FAIL build wasip2 listen probe"; fail=1
    else
        out=$(timeout 20 wasmtime run -Sinherit-network -Sallow-ip-name-lookup target/cremona/cremona_wasip2_listen_probe.wasm 2>/dev/null) || true
        case "$out" in
            *18124*4*"ping"*) echo "ok (run) wasip2 std.net listen/connect/accept" ;;
            *) echo "FAIL run wasip2 listen probe: got '$out'"; fail=1 ;;
        esac
    fi
    # Integrated component build (S15): CLI synthesizes WIT + links
    # the component itself; the spike drives it and host-calls exports.
    if command -v wit-bindgen >/dev/null 2>&1 || [ -n "${CREMONA_WIT_BINDGEN:-}" ]; then
        if ./scripts/wasm_component_spike.sh > /tmp/cremona_wasm_comp.out 2>&1 && grep -q "COMPONENT-CALL OK" /tmp/cremona_wasm_comp.out; then
            echo "ok (run) wasip2 component exports via --export"
        else
            echo "FAIL component spike:"; cat /tmp/cremona_wasm_comp.out; fail=1
        fi
    else
        echo "SKIP wasip2 component (no wit-bindgen on PATH)"
    fi
    # Threads (S16): CLI threads build + custom thread-spawn host
    # (the wasmtime CLI itself has no thread-spawn host).
    if [ -x "$HOME/wasi-sdk/bin/clang" ] || command -v clang >/dev/null 2>&1; then
        if ./scripts/wasm_thread_spike.sh > /tmp/cremona_wasm_thread.out 2>&1 && grep -q "ok (run) wasip1-threads" /tmp/cremona_wasm_thread.out; then
            echo "ok (run) wasip1-threads par via custom host"
        elif grep -q "SKIP" /tmp/cremona_wasm_thread.out; then
            echo "SKIP wasip1-threads (see wasm_thread_spike.sh output)"
        else
            echo "FAIL thread spike:"; cat /tmp/cremona_wasm_thread.out; fail=1
        fi
    fi
    # TLS (S17): p2 works only with OpenSSL wasi archives linked.
    SSLDIR=${CREMONA_WASM_OPENSSL_DIR:-/tmp/cremona-openssl-wasi}
    if [ -f "$SSLDIR/lib/libssl.a" ] && command -v python3 >/dev/null 2>&1 && command -v openssl >/dev/null 2>&1; then
        if CREMONA_WASM_OPENSSL_DIR="$SSLDIR" ./scripts/wasm_tls_probe.sh p2 > /tmp/cremona_wasm_tls.out 2>&1 && grep -q "ok (p2)" /tmp/cremona_wasm_tls.out; then
            echo "ok (run) wasip2 TLS via OpenSSL wasi archives"
        else
            echo "FAIL tls probe:"; cat /tmp/cremona_wasm_tls.out; fail=1
        fi
    else
        echo "SKIP wasip2 TLS (no OpenSSL wasi prefix; run scripts/wasm_openssl_build.sh)"
    fi
    # TLS stays gated on p1 and on p2 without the OpenSSL prefix.
    printf 'fun main() { match (tls_ssl_write(9, "x".clone())) { Ok(n) -> println(n), Err(e) -> println(e), } }\n' > /tmp/cremona_wasip2_tls_probe.cremona
    if env -u CREMONA_WASM_OPENSSL_DIR -u CREMONA_WASM_FOREIGN_ARCHIVES CREMONA_TARGET=wasm32-wasip2 "$CREMONA" check /tmp/cremona_wasip2_tls_probe.cremona 2>&1 | grep -q "E0801.*wasm32-wasip2"; then
        echo "ok (gate) tls_ssl_write rejected on wasip2"
    else
        echo "FAIL gate: tls_ssl_write not rejected on wasip2"; fail=1
    fi
else
    echo "SKIP wasip2 runs (no wasmtime/wasi clang; install wasi-sdk + wasmtime to enable)"
fi

exit $fail
