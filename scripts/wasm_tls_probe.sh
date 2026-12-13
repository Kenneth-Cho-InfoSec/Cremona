#!/bin/sh
# S17 probe: Cremona std.tls client against a local Python TLS server.
# Native mode uses dlopen libssl; wasip2 mode static-links the
# OpenSSL-wasi prefix ($CREMONA_WASM_OPENSSL_DIR, default
# /tmp/cremona-openssl-wasi; build via scripts/wasm_openssl_build.sh).
# Usage: wasm_tls_probe.sh [native|p2|all]   (default: all available)
set -eu
cd "$(dirname "$0")/.."
CREMONA=${CREMONA:-./target/debug/cremona}
cargo build -q 2>/dev/null || cargo build
MODE=${1:-all}
SSLDIR=${CREMONA_WASM_OPENSSL_DIR:-/tmp/cremona-openssl-wasi}
PORT=18443

command -v python3 >/dev/null 2>&1 || { echo "SKIP tls probe (no python3)"; exit 0; }
command -v openssl >/dev/null 2>&1 || { echo "SKIP tls probe (no openssl CLI for cert)"; exit 0; }

work=$(mktemp -d /tmp/cremona_tls_probe.XXXXXX)
openssl req -x509 -newkey rsa:2048 -keyout "$work/key.pem" -out "$work/cert.pem" \
    -days 2 -nodes -subj "/CN=localhost" >/dev/null 2>&1
cat > "$work/server.py" <<EOF
import ssl, socket, sys
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
ctx.load_cert_chain('$work/cert.pem', '$work/key.pem')
srv = socket.socket(); srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(('127.0.0.1', $PORT)); srv.listen(1); srv.settimeout(30)
conn, _ = srv.accept()
tls = ctx.wrap_socket(conn, server_side=True)
data = tls.recv(1024)
print('server got:', data.decode(), flush=True)
tls.sendall(b'tls-ok reply')
tls.close(); srv.close()
EOF
cat > "$work/tls_probe.cremona" <<'EOF'
import std.tls::tls_connect;
import std.tls::tls_read;
import std.tls::tls_write;
import std.tls::tls_shutdown;
import std.tls::TlsStream;

fun main() {
    match (tls_connect("127.0.0.1".clone(), 18443)) {
        Ok(s) -> {
            match (tls_write(&s, "hello tls".clone())) {
                Ok(n) -> println(n),
                Err(e) -> println(e),
            }
            match (tls_read(&s, 64)) {
                Ok(b) -> println(b),
                Err(e) -> println(e),
            }
            var m: Write<TlsStream> = s;
            println(tls_shutdown(&mut m));
        },
        Err(e) -> println(e),
    }
}
EOF

run_one() {
    label=$1; shift
    (nohup timeout 40 python3 "$work/server.py" > "$work/server.log" 2>&1 &)
    sleep 1
    out=$(timeout 30 "$@" "$work/tls_probe.cremona" 2>/dev/null) || true
    sleep 1
    server_got=$(grep "server got" "$work/server.log" || true)
    case "$out" in
        *"tls-ok reply"*)
            case "$server_got" in
                *"hello tls"*)
                    echo "ok ($label) client: $(printf %s "$out" | tr '\n' ' ')"
                    echo "     $server_got"
                    return 0 ;;
            esac
            ;;
    esac
    echo "FAIL ($label) client output: '$out'"; cat "$work/server.log"; return 1
}

fail=0
if [ "$MODE" = "native" ] || [ "$MODE" = "all" ]; then
    run_one native "$CREMONA" run || fail=1
fi
if [ "$MODE" = "p2" ] || [ "$MODE" = "all" ]; then
    if [ -f "$SSLDIR/lib/libssl.a" ]; then
        CREMONA_WASM_OPENSSL_DIR="$SSLDIR" run_one p2 \
            env CREMONA_WASM_OPENSSL_DIR="$SSLDIR" "$CREMONA" --target wasm32-wasip2 run || fail=1
    else
        echo "SKIP (p2) no OpenSSL wasi libs at $SSLDIR (run scripts/wasm_openssl_build.sh)"
    fi
fi
exit $fail
