#!/bin/sh
# Build OpenSSL 3.5.0 static libs for wasm32-wasip2 (S17).
# Usage: scripts/wasm_openssl_build.sh [prefix]
# Default prefix: /tmp/cremona-openssl-wasi (include/ + lib/).
# Then: CREMONA_WASM_OPENSSL_DIR=<prefix> cremona --target wasm32-wasip2 ...
# Idempotent: skips when $prefix/lib/libssl.a already exists.
set -eu
cd "$(dirname "$0")/.."
PREFIX=${1:-/tmp/cremona-openssl-wasi}
WORK=${CREMONA_OPENSSL_WORK:-/tmp/cremona-openssl-build}
VERSION=3.5.0

if [ -f "$PREFIX/lib/libssl.a" ] && [ -f "$PREFIX/lib/libcrypto.a" ]; then
    echo "ok (cached) OpenSSL wasi libs at $PREFIX/lib"
    exit 0
fi

CLANG=${CREMONA_WASI_CLANG:-}
[ -n "$CLANG" ] || [ ! -x "$HOME/wasi-sdk/bin/clang" ] || CLANG="$HOME/wasi-sdk/bin/clang"
[ -n "$CLANG" ] || CLANG=$(command -v clang || true)
[ -n "$CLANG" ] || { echo "FAIL: no wasi clang (install wasi-sdk or set CREMONA_WASI_CLANG)"; exit 1; }
SYSROOT=$(dirname "$(dirname "$CLANG")")/share/wasi-sysroot

mkdir -p "$WORK"
cd "$WORK"
if [ ! -f "openssl-$VERSION.tar.gz" ]; then
    curl -sL -o "openssl-$VERSION.tar.gz" \
        "https://github.com/openssl/openssl/releases/download/openssl-$VERSION/openssl-$VERSION.tar.gz"
fi
rm -rf "openssl-$VERSION"
tar -xzf "openssl-$VERSION.tar.gz"
cd "openssl-$VERSION"

# wasi-libc has no socketpair: make the RIO notifier unavailable
# (classic SSL_set_fd path is unaffected).
python3 - <<'PY'
import pathlib
p = pathlib.Path("ssl/rio/rio_notifier.c"); s = p.read_text()
if "defined(__wasi__)" not in s:
    old = '''    if (socketpair(domain, type, 0, fds) < 0) {
        ERR_raise_data(ERR_LIB_SYS, get_last_sys_error(),
                       "calling socketpair()");
        return 0;
    }'''
    assert old in s
    new = '''#if defined(__wasi__)
    /* wasi-libc has no socketpair; RIO notifier unavailable. */
    (void)domain; (void)type; (void)fds;
    return 0;
#else
''' + old + '''
#endif'''
    s = s.replace(old, new, 1)
    p.write_text(s)
print("rio_notifier patched (or already patched)")
PY

CC="$CLANG --target=wasm32-wasip2 --sysroot=$SYSROOT \
-D_WASI_EMULATED_SIGNAL -D_WASI_EMULATED_GETPID \
-D_WASI_EMULATED_PROCESS_CLOCKS -DOPENSSL_NO_UNIX_SOCK"
CC="$CC" ./Configure no-shared no-asm no-threads no-dso no-tests \
    no-secure-memory no-ui no-afalgeng --prefix="$PREFIX" >/dev/null

# build_sw generates headers then fails in apps/ (syslog.h absent in
# wasi sysroot) - expected; the library targets below are the product.
make -j"${JOBS:-2}" build_sw >/dev/null 2>&1 || true
make -j"${JOBS:-2}" libcrypto.a libssl.a

mkdir -p "$PREFIX/lib" "$PREFIX/include"
cp libssl.a libcrypto.a "$PREFIX/lib/"
cp -r include/openssl "$PREFIX/include/"
echo "ok OpenSSL wasi prefix at $PREFIX (lib/libssl.a, lib/libcrypto.a, include/openssl)"
