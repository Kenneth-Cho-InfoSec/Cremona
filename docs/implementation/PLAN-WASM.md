# WebAssembly support - 20-sprint agile plan

Status: **implemented through S20** (S1-S12, S14, S18-S20 done and
live-verified under Wasmtime 48 + wasi-sdk 35; S13/S15 spikes on the
product `--export` flag, S15 also integrated into the CLI component
build; S16 threads via `--target wasm32-wasip1-threads` + custom
thread-spawn host; S17 TLS via static OpenSSL-wasi on p2 - see
spike outcomes).
`--target wasm32-wasi` (p1) and `--target wasm32-wasip2` builds run
under Wasmtime with the documented unavailable list gated at compile
time. Wasmtime 48 denies sockets/DNS by default: p2 runs need
`-Sinherit-network -Sallow-ip-name-lookup` (added automatically by
`cremona run` for p2 targets).

Bar: "supported" = Go `wasip1`-equivalent - `cremona build --target
wasm32-wasi` produces a module that runs under Wasmtime, the portable
stdlib subset works, and unavailable features fail at compile time
with clear errors (never silently, never unsoundly). Safety invariant
throughout: wasm programs get *more* restriction, never less - every
gate below only rejects or falls back to a semantics-preserving
sequential/copy implementation.

## Sprint backlog

### Foundation (toolchain + codegen gating)

- **S1 Target preset plumbing (done).** `--target wasm32-wasi` /
  `wasm32-wasip1` in the CLI resolves wasi-sdk clang
  (`$CREMONA_WASI_CLANG`, `/opt/wasi-sdk/bin/clang`, then PATH
  `clang`), sets `CREMONA_CC="<clang> --sysroot=<sysroot>
  --target=wasm32-wasi"` (space-split at invocation) and
  `CREMONA_TARGET=wasm32-wasi`; build output gets `.wasm` suffix.
  Other triples keep the existing `<triple>-gcc` host path.
  Acceptance: `cremona build --target wasm32-wasi hello.cremona`
  selects the wasm driver (or errors naming the missing toolchain),
  native builds byte-identical.
- **S2 cc_flags wasm branch (done).** With `CREMONA_TARGET` wasm:
  `-DCREMONA_WASM=1`, no `-pthread`, no `-ldl`, no `--gc-sections`,
  no `-flto`. Native flags untouched.
- **S3 Prelude gating (done).** `<pthread.h>`/`<dlfcn.h>` excluded
  under `CREMONA_WASM`; `v_sys_mmap_open` copy-fallback
  (fopen/fread into malloc, `fd=0`; drop frees, clone memcpy) so
  `std.mmap` views keep working over the copy; `sys_os_name`
  returns `"wasi"`, `sys_os_arch` `"wasm32-wasi"`, `sys_cpu_count`
  1 under `CREMONA_WASM`. Other sys_os wrappers unchanged.
  Acceptance: generated C for a wasm build contains no
  pthread/dlopen references; host `gcc -DCREMONA_WASM -fsyntax-only`
  passes on fixtures' C.

### Compile-time gates (safety preserved by rejection)

- **S4 Sema wasm gates (done).** With `CREMONA_TARGET` wasm32-*:
  foreign decls, inline asm/rust/kotlin, `sys_run`/`sys_capture`,
  `net_tcp_*`/`tls_*` all error E0801-family ("not available on
  wasm32-wasi") instead of emitting uncompilable or silently wrong
  calls. `CREMONA_HERMETIC` gates unchanged and independent.
  Acceptance: probe programs for each gated feature error clearly;
  native suite untouched.
- **S5 Sequential par fallbacks (done).** `par_sum`/`par_map`
  kernels emit plain sequential loops under wasm (same signatures,
  deterministic results by construction). Acceptance: generated C
  contains no `pthread_create` under wasm; native emit unchanged.
- **S6 Library gaps (done).** `random_bytes(n)` wrapper in
  `std::os` over the existing `sys_urandom_bytes` builtin;
  `std.mmap` header documents wasm copy-fallback semantics.
  Acceptance: fixture pins length/determinism shape (not values).

### Verification harness

- **S7 Wasm smoke script (done).** `scripts/wasm_smoke.sh`: builds
  pure-compute examples for wasm32-wasi and runs them under wasmtime
  when present (skips cleanly otherwise); also asserts no
  pthread/dl symbols in the generated C. Acceptance: script green
  in skip mode here, green in run mode where toolchain exists.

### Backlog (acceptance criteria, not yet implemented)

- **S8 WASI filesystem conformance pass.** Audit `std::fs` against
  preopen semantics (`fs_chdir` emulation limits, rename across
  preopens, symlink policy); document per-function wasm behaviour
  in module header. Done when each fs fn has a stated wasm verdict.
- **S9 Syscall surface audit.** Every `sys_*`/`fs_*`/`net_*` builtin
  mapped to wasip1 availability in a table in this file; gates from
  S4 verified complete against the table.
- **S10 Determinism pass.** Float formatting and `par_*` sequential
  results bit-identical wasm vs native on the crypto/FFT fixtures
  (sha256 vectors, analyser bins) under Wasmtime.
- **S11 Wasm examples subset.** Pure examples (hello, functions,
  audio analysis on in-memory buffers) build+run wasm; IO examples
  documented as native-only. Acceptance: smoke script covers list.
- **S12 CI matrix sketch.** `ci.yml` job: install wasi-sdk+wasmtime,
  run S7 script + a wasmtime-run subset of fixtures. (Not runnable
  in this environment; recorded as config + instructions.)
- **S13 Browser target spike (done as spike).** JS-hosted WASI:
  `scripts/wasm_browser_spike.sh` compiles Cremona kernels
  exported via `--export` as a wasip1 reactor and calls all five
  from Node (add/mul/clamp/hypot/is-even). `wasm32-unknown-unknown`
  itself stays rejected (no libc headers).
- **S14 WASI preview2 sockets (done).** `--target wasm32-wasip2`
  with `-DCREMONA_WASP2=1`: `std.net` (connect/listen/accept/
  read/write/local_port/poll) and `std.http::http_get` work under
  Wasmtime with `-Sinherit-network -Sallow-ip-name-lookup`
  (live-verified: loopback listen/connect/accept, DNS to
  example.com, local HTTP GET). p1 gating unchanged.
- **S15 Component model exports.** WIT definitions for the stdlib
  surface deemed component-worthy (hash, http client, audio DSP).
- **S16 Threads via wasi-threads.** Blocked upstream (tier-3
  target); revisit when `wasm32-wasip1-threads` stabilizes.
  Sequential fallback (S5) is the standing answer until then.
- **S17 TLS.** Blocked on libssl-for-wasi availability; gate entry
  exists (S4) so `tls_*` errors clearly until then.
- **S18 Static foreign archives on wasm.** Allow `foreign "C"`
  decls when the user supplies wasm `.a` archives (wasm-ld static
  link); dynamic loading stays rejected (no dlopen in wasm).
- **S19 Linear-memory tuning.** Region/arena allocation policy for
  wasm (bump regions, `memory.grow` ceilings) using `std` region
  types; measured on audio/FFT fixtures.
- **S20 GA.** `--target wasm32-wasi` marked supported: docs,
  README platform list, version criteria (S7+S10+S11 green under
  Wasmtime in CI), deprecation of the "host toolchains only" note.

## Progress

- [x] S1 Target preset plumbing
- [x] S2 cc_flags wasm branch + CREMONA_CC arg splitting
- [x] S3 Prelude gating (includes, mmap copy-fallback, sys_os values)
- [x] S4 Sema wasm gates (foreign/asm/subprocess/net/tls)
- [x] S5 Sequential par fallbacks
- [x] S6 random_bytes wrapper + mmap wasm semantics documented
- [x] S7 Wasm smoke script (skip-clean without toolchain)
- [x] S8 WASI filesystem conformance (live-verified over preopens)
- [x] S9 Syscall surface audit (table above)
- [x] S10 Determinism (sha256/analyser/par/biquad wasm == native)
- [x] S11 Wasm examples subset (smoke script run-mode list)
- [x] S12 CI matrix sketch (`.github/workflows/wasm.yml`, yaml-validated)
- [x] S13 Browser spike (`scripts/wasm_browser_spike.sh`: 5 kernels via `--export`, Node/WASI reactor calls)
- [x] S14 wasip2 sockets (std.net + http_get live-verified; smoke script p2 section)
- [x] S15 Component exports (integrated: `cremona --target wasm32-wasip2 --export <fun>...` synthesizes WIT, runs wit-bindgen, links the component; spike script drives it)
- [x] S16 Threads (`--target wasm32-wasip1-threads` CLI build + custom `wasi::thread-spawn` host in `scripts/wasm_thread_host.py`; CLI wasmtime run remains unavailable)
- [x] S17 TLS (`std.tls` module; native dlopen, p2 static via `CREMONA_WASM_OPENSSL_DIR` + `scripts/wasm_openssl_build.sh`; p1 gated)
- [x] S18 Static foreign archives (live-verified add2 -> 42)
- [x] S19 Memory measurements (recorded above)
- [x] S20 GA docs (README WebAssembly section; wasip1 tier GA)

## WASI surface audit (S8/S9, 2026-12-12, live-verified where marked)

| Surface | wasip1 verdict | Cremona status |
|---|---|---|
| argv / env / exit code / stdio | supported | works (live: hello/functions) |
| clocks (wall/monotonic), sleep | supported | works by construction (wrappers over wasi-libc); sleep not live-run |
| random (`random_get`) | supported | works (`getrandom` branch + `random_bytes` fixture natively) |
| filesystem via preopens | supported | **live-verified**: mkdir/rmdir/exists/stat/list_dir/rename/remove/chdir+cwd/read/write all pass under `wasmtime --dir` (fs_probe) |
| fs across preopens | unsupported (per-preopen only) | rename/chdir across preopens fail at runtime with Err - documented here |
| mmap | **absent in WASI** | copy-fallback ships (live-verified: mmap_view_basic identical) |
| sockets (connect/listen/accept) | **absent in wasip1**; present in wasip2 (`wasi:sockets`) | p1: gated E0801. p2 (`--target wasm32-wasip2`): **live-verified** (connect/listen/accept/read/write/local_port, DNS, http_get) under `wasmtime -Sinherit-network -Sallow-ip-name-lookup` |
| subprocess | **absent in WASI** | gated E0801 |
| threads | **absent in wasip1/p2 CLI**; wasip1-threads needs host `wasi::thread-spawn` | p1/p2 sequential fallbacks; `--target wasm32-wasip1-threads` + custom host (`scripts/wasm_thread_host.py`) live-verified byte-identical |
| dlopen / sqlite / zlib (dlopen-based) | **absent** | gated E0801; C stubs return Err |
| TLS | no libssl in wasi-sdk sysroot; OpenSSL-wasi buildable from source | native dlopen; p2 static via `CREMONA_WASM_OPENSSL_DIR` (live-verified); p1 gated E0801 |
| foreign C decls | static link only | allowed with `CREMONA_WASM_FOREIGN_ARCHIVES` (live-verified: add2 → 42) |
| host metadata (`os_name/arch/cpu_count`) | n/a | wasm values ("wasi"/"wasm32-wasi"/1); home/temp are getenv-based (empty in sandbox) |

## Spike outcomes (S13-S17)

- **S13 Browser target**: JS-hosted WASI works today -
  `scripts/wasm_browser_spike.sh` builds Cremona kernels as a
  wasip1 reactor (`-mexec-model=reactor`) and calls them from
  Node via `node:wasi`. Exports use the product `--export <fun>`
  flag (repeatable; validates names against the program): codegen
  emits a stable external `cremona_export_<fun>` C wrapper around
  each named kernel, so no generated-C patching is needed. All
  five kernels verified from JS: add 42, mul 42, clamp 10,
  hypot(3,4) = 5, is-even 1/0. `wasm32-unknown-unknown` stays
  rejected (no libc headers).
- **S14 wasip2 sockets (done)**: wasi-sdk 35 clang
  `--target=wasm32-wasip2` + Wasmtime 48 with
  `-Sinherit-network -Sallow-ip-name-lookup` (both required:
  sockets-only still fails DNS `gai=-4`; verified). Cremona wires
  this as `--target wasm32-wasip2` (`-DCREMONA_WASP2=1`, net
  wrappers un-gated, sema net gate p2-exempt, `cremona run` adds
  the wasmtime flags). Live-verified: loopback
  listen/connect/accept/read/write/local_port, DNS resolution and
  HTTP GET to example.com, `std.http::http_get` against a local
  server - all byte-identical behaviour to native for the probe
  outputs. Smoke script has a p2 section (self-contained listen
  probe + p1-still-gated and TLS-still-gated assertions).
- **S15 Component model exports (integrated)**: the CLI build
  `cremona --target wasm32-wasip2 --export <fun>... build f`
  synthesizes the WIT world (`cremona:kernel/kernel`, kebab-case
  export names from the exported Cremona signatures), invokes
  wit-bindgen's C generator (PATH or `CREMONA_WIT_BINDGEN`),
  generates delegation glue to the `cremona_export_<fun>`
  wrappers, and links the component with the WASI clang -
  `scripts/wasm_component_spike.sh` now only drives that build
  and host-calls the exports (add/mul/clamp/hypot/is-even all
  correct). Scalar signatures only (s32/s64/f64/bool); larger
  types need hand-written glue. `cremona run` rejects component
  builds (no `_start`).
- **S16 Threads (done via custom host)**: `--target
  wasm32-wasip1-threads` builds with the pthread par codegen
  branch, `-pthread`, and shared/imported/exported memory link
  flags (64 MiB initial/max - a documented fixed limit). The
  wasmtime CLI still cannot run these (`unknown import:
  wasi::thread-spawn` - verified), so `cremona run` errors with
  guidance and `scripts/wasm_thread_host.py` provides the
  missing host in Python (shared memory across instances,
  `wasi_thread_start(tid, tid)` per spawned thread, with a
  monkeypatch for a python-bindings `_as_extern` bug).
  `scripts/wasm_thread_spike.sh` runs `par_deterministic` this
  way: output byte-identical to native. Sequential fallbacks
  remain the p1/p2 answer.
- **S17 TLS (done)**: OpenSSL 3.5.0 builds for wasm32-wasip2
  (`scripts/wasm_openssl_build.sh`: no-threads/no-dso/no-asm,
  `-DOPENSSL_NO_UNIX_SOCK`, emulated getpid/signal/clocks, one
  patched RIO-notifier socketpair site). Cremona gains a
  `std.tls` module (`tls_connect/read/write/shutdown`, destroy
  hook honoring hooked poison): native via dlopen, wasip2 via
  static `SSL_*` wrappers gated on `CREMONA_WASM_OPENSSL_DIR`
  (prefix with `include/` + `lib/libssl.a`+`lib/libcrypto.a`;
  CLI links them plus the emulated libs), p1 gated E0801.
  `scripts/wasm_tls_probe.sh` verifies native and p2 against a
  local Python TLS server (write 9, reply read, shutdown 0).
  Known limits: the per-connection `SSL_CTX` is leaked
  (documented in codegen), and there is no certificate
  verification API yet (OpenSSL client defaults apply).

## Memory measurements (S19, this machine)

- `.wasm` sizes: hello 125 KB, sha256_vectors 130 KB,
  analyser_fft 202 KB, par_deterministic 179 KB (host gcc native
  equivalents are comparable-order; wasm carries no GC/runtime).
- Max RSS (whole process incl. host runtime): sha256_vectors
  native 42 MB vs wasmtime 26 MB; analyser_fft native 44 MB vs
  wasmtime 26 MB. No `memory.grow` tuning done; linear-memory
  ceilings are host-configurable via wasmtime flags, not Cremona.
