# Implementation Plan: Rust Backend by Default

## Overview

Keep Cremona's Rust front end and checked program representation. Add a Rust source backend and make it the default for `build`, `run`, and other commands that compile programs. Keep the existing C11 backend available through `--backend c11`. Persist generated `.rs` or `.c` source under the target directory, then invoke the selected compiler. Add `--emit asm` so `build` can emit assembly from either backend. Ship a pinned Rust toolchain with Cremona's release package so users do not need a separately installed `rustc`.

The plan assumes the first bundled release target is `x86_64-unknown-linux-gnu`, the only target currently exercised by `.github/workflows/ci.yml`. Cross targets can be enabled when their Rust standard libraries and link environments are included in a release bundle.

## Current Architecture

- `crates/cremona_core/src/pipeline.rs` produces the checked representation consumed by codegen.
- `crates/cremona_core/src/codegen.rs::lower` currently emits C11. The same module provides `find_cc`, `cc_flags`, and `cc_build_profile`.
- `crates/cremona_cli/src/main.rs::build_exe` writes `<stem>.c`, invokes the C compiler, and caches the executable using `exe_digest` plus a C-source hash. `run_pass_file` has a separate C-only compile path used by `cremona test` and documentation fixtures.
- CLI parsing and help text live in `main.rs`; `apply_target` currently maps `--target <triple>` to `<triple>-gcc`.
- `front_end.rs` and `codegen_fp.rs` contain C-output assertions. The integration fixture suite exercises runtime behavior.
- `cremona install <file>` installs the user's compiled program. It is not an installer for Cremona itself and must keep that meaning.
- `.github/workflows/ci.yml` currently tests on Ubuntu and installs GCC. There is no release bundling workflow yet. `rust-toolchain.toml` currently follows `stable`; the inspected toolchain is Rust 1.100.0.

## Architecture Decisions

1. **Backend selection:** add `codegen::Backend::{Rust, C11}` and `--backend rust|c11`. Rust is the final default. Keep the old C implementation and its `cc` flags intact as `generate_c11`/`lower_c11`; don't silently use C when Rust codegen fails.
2. **Artifact selection:** `build` keeps producing an executable by default. Generated backend source is retained as `target/cremona/<backend>/<triple>/<stem>.rs` or `.c`. Add `cremona build <file> --emit asm`, which emits `.s` and skips linking. Rust uses bundled `rustc --emit=asm`; C11 uses the selected C compiler with `-S`. `run` rejects `--emit asm` because it needs an executable.
3. **Bundled compiler:** use a pinned Rust 1.100.0 toolchain for generated programs. Package `rustc`, its host `rust-std`, LLVM/codegen libraries, sysroot files, and license notices next to the Cremona executable. Runtime compilation must work offline and must not invoke Cargo or download toolchains. `CREMONA_RUSTC` is a development/test override. Packaged releases prefer their bundled toolchain; source builds may use PATH when no bundle is present.
4. **Native linking:** bundling `rustc` removes the installed-Rust requirement. A host linker and system SDK/CRT may still be needed for executable output. `--emit asm` only needs the code generator. Fully self-contained linking is a separate scope unless release testing shows the normal host linker is unavailable.
5. **Compiler isolation:** compiler processes use `std::process::Command` with separate arguments, never a shell. Rust's target triple must be present in the packaged sysroot. For C11, retain the existing `<triple>-gcc` behavior.
6. **Cache correctness:** compiled artifacts and sidecars are namespaced by backend and target. The build identity includes source digest, Cremona version, backend, target, profile/LTO, generated-source digest, and the selected compiler/toolchain identity. `cremona.lock` remains a source/dependency lock and does not record the chosen backend.
7. **Parity before cutover:** keep C11 tests and behavior while Rust coverage grows. Switch the default only after all checked-in runtime fixtures pass through both backends.

## Exact Code Changes

### Core code generation

- In `crates/cremona_core/src/codegen.rs`, add the `Backend` enum and a dispatcher such as `generate(checked, backend)`. Rename the existing `lower` implementation to `generate_c11` (or `lower_c11`) without changing its output. Keep `cc_flags`, `find_cc`, and `cc_build_profile` for C11.
- Add `crates/cremona_core/src/codegen/rust/mod.rs` as the Rust emitter entry point. It consumes the same `Checked` value and returns generated Rust source or an `Ice`.
- Split the emitter into `types.rs` (Cremona-to-Rust type and ADT mapping), `emit.rs` (functions, statements, expressions, control flow), `runtime.rs` (common generated helpers), `numeric.rs` (numeric and matrix kernels), and `io.rs` (formatting, JSON/CSV, file, process, and concurrency helpers). Use Rust standard-library types where their behavior matches Cremona; do not add external Rust crate dependencies to generated programs.
- Map ownership-checked values to Rust ownership deliberately: owned values move, borrowed uses emit references, and clone operations emit explicit clones. Preserve Cremona's integer overflow and floating-point rules instead of accepting Rust debug/release defaults or LLVM fast-math changes.
- Update C-specific assertions in `crates/cremona_core/tests/front_end.rs` and `codegen_fp.rs` to call the explicitly named C11 generator. Add backend tests that compile generated Rust with the pinned compiler and check representative output/exit behavior.

### CLI and compiler driver

- Add `crates/cremona_cli/src/toolchain.rs` for Rust compiler discovery, compiler identity, compile/link, and assembly emission. Resolve in this order: explicit `CREMONA_RUSTC`; bundled toolchain relative to the Cremona install prefix; PATH only for developer/source builds. In release bundles, report a clear error if the bundled compiler is missing.
- Add a small `crates/cremona_cli/build.rs` that records Cargo's `TARGET` triple as a compile-time value so the executable can locate its matching bundled toolchain without guessing from `ARCH`/`OS`.
- Extend `BuildOpts` with `backend`, target triple, and output kind. Parse `--backend rust|c11` and `--emit exe|asm` before the script `--` separator; default to Rust and executable output. Update `get_path`, `apply_target`, `print_help`, and run-argument cleanup accordingly. Route `--target` to rustc for Rust (and reject targets absent from the bundled sysroot); retain `<triple>-gcc` for C11.
- Refactor `build_exe` around a shared `compile_checked` path: frontend, selected generator, write `.rs`/`.c`, invoke the matching compiler, write the selected artifact, and update the cache only after success. Use a separate assembly build path for `--emit asm` that does not link.
- Update `cmd_build`, `cmd_run`, `cmd_watch`, `cmd_repl`, `cmd_eval`, `cmd_package`, `cmd_install`, and `cmd_update` to pass the selected backend through every compilation path. Keep `cmd_package` packaging user source and `cmd_install` installing the resulting user program.
- Replace the C-only compile block in `run_pass_file` with the shared backend path so `cremona test`, `test --doc`, and examples exercise the selected backend. Add CLI tests for default Rust, explicit C11, assembly output, invalid backend/emission values, and flags after `--` remaining program arguments.
- Namespace executable/source/assembly paths and cache sidecars under backend and target. Extend `exe_digest` and the generated-source hash inputs with all build-affecting settings and toolchain identity. Preserve the source-only `cremona.lock` format.

### Toolchain distribution and docs

- Change `rust-toolchain.toml` from `stable` to `1.100.0` and use the same version in CI and release bundling.
- Add `scripts/bundle-rust-toolchain.sh` to stage the pinned host toolchain, Rust standard library, compiler/LLVM runtime libraries, and license notices under `lib/cremona/toolchains/<triple>/`. Do not commit toolchain binaries to Git.
- Add `scripts/package-release.sh` and `.github/workflows/release.yml` to package `bin/cremona`, the matching `lib/cremona/toolchains/<triple>/` tree, and `share/cremona/licenses/` into a relocatable archive. Start with `x86_64-unknown-linux-gnu`, matching the current CI host.
- Update `.github/workflows/ci.yml` to use the pinned Rust version, test both backends, check assembly emission, and verify the release bundle can compile a small program without PATH rustc. Keep GCC installed so C11 remains covered.
- Update `README.md` examples and architecture text: Rust is the default backend; show `--backend c11` and `--emit asm`; document that releases bundle rustc but native executable linking may still need the host linker/SDK; document the initial supported bundled target.

## Task List

### Phase 1: Preserve C11 and Establish the Backend Contract

#### Task 1: Add explicit codegen backend API

**Description:** Add a backend enum and dispatcher while retaining the existing C11 emitter unchanged. Make existing C assertions explicit about selecting C11.

**Acceptance criteria:**
- [ ] Existing C11 output remains byte-for-byte unchanged for representative programs.
- [ ] Core callers can request Rust or C11 through one backend API.
- [ ] C source assertions no longer depend on the eventual default backend.

**Verification:** `cargo test -p cremona_core`; focused C11 codegen tests.

**Files likely touched:** `crates/cremona_core/src/codegen.rs`, `crates/cremona_core/tests/front_end.rs`, `crates/cremona_core/tests/codegen_fp.rs`.

**Estimated scope:** Medium.

#### Task 2: Add backend-aware compiler and assembly driver

**Description:** Add Rust compiler resolution/invocation and `--emit asm` support, first using `CREMONA_RUSTC` or PATH for development. Rust source must be passed to rustc as an argument, with no shell interpolation.

**Acceptance criteria:**
- [ ] A Rust source file compiles to an executable and to `.s` with the same profile selection.
- [ ] C source compiles to executable and `.s` using the retained C compiler.
- [ ] Missing compiler, invalid backend, and unsupported Rust target errors identify the failing tool/option.

**Verification:** focused toolchain unit/integration tests with a temporary Rust source and C source.

**Files likely touched:** `crates/cremona_cli/src/toolchain.rs`, `crates/cremona_cli/src/main.rs`, `crates/cremona_cli/tests/backend.rs`.

**Estimated scope:** Medium.

### Phase 2: Implement Rust Code Generation in Working Slices

#### Task 3: Emit scalar types, functions, and control flow

**Description:** Create the Rust backend modules and generate valid source for primitive types, functions, locals, arithmetic, calls, branches, loops, returns, printing, and `main`.

**Acceptance criteria:**
- [ ] Representative source programs compile with the pinned rustc and match expected stdout/exit status.
- [ ] Generated names are deterministic and collisions are handled.
- [ ] No generated program needs Cargo or external crates.

**Verification:** focused Rust codegen tests plus scalar/control-flow fixtures.

**Files likely touched:** `crates/cremona_core/src/codegen.rs`, `crates/cremona_core/src/codegen/rust/mod.rs`, `crates/cremona_core/src/codegen/rust/types.rs`, `crates/cremona_core/src/codegen/rust/emit.rs`, `crates/cremona_core/tests/codegen_rust.rs`.

**Estimated scope:** Large; implement as a separate focused slice.

#### Task 4: Map ownership, user ADTs, and containers

**Description:** Translate checked moves/borrows, clones, structs, enums, `Option`, `Result`, arrays, vectors, and generic instantiations into Rust types and operations.

**Acceptance criteria:**
- [ ] Move/use-after-move and borrow cases accepted by Cremona produce Rust that compiles without changing Cremona diagnostics.
- [ ] String/vector clone, move, drop, and mutation behavior matches current C11 fixtures.
- [ ] ADT layout and pattern/match behavior pass backend parity cases.

**Verification:** focused ownership/ADT/container fixtures run on both backends.

**Files likely touched:** `crates/cremona_core/src/codegen/rust/types.rs`, `crates/cremona_core/src/codegen/rust/emit.rs`, `crates/cremona_core/src/codegen/rust/runtime.rs`, `crates/cremona_core/tests/codegen_rust.rs`.

**Estimated scope:** Large; split further if a single slice exceeds one implementation session.

#### Task 5: Port numeric, floating-point, and matrix operations

**Description:** Implement numeric casts/operators, vectors, arrays, matrices, decompositions, and other numerical kernels in Rust runtime helpers while preserving Cremona's overflow and floating-point semantics.

**Acceptance criteria:**
- [ ] Integer edge cases match the existing C11 behavior in debug and release profiles.
- [ ] Floating-point tests match for NaN, infinities, signed zero, `sqrt`, and contraction-sensitive expressions.
- [ ] Matrix/array bounds, allocation limits, and numerical fixture outputs match C11.

**Verification:** focused `codegen_fp` replacements plus numerical/matrix fixture runs on both backends.

**Files likely touched:** `crates/cremona_core/src/codegen/rust/numeric.rs`, `crates/cremona_core/src/codegen/rust/runtime.rs`, `crates/cremona_core/tests/codegen_rust.rs`.

**Estimated scope:** Large.

#### Task 6: Port I/O and system runtime operations

**Description:** Implement formatting, JSON/CSV, file operations, arguments, process/thread helpers, and other runtime functions currently supplied by the C prelude and system helpers.

**Acceptance criteria:**
- [ ] Every currently passing runtime fixture has a Rust backend implementation.
- [ ] Output formatting, error handling, exit codes, and file/process behavior match C11.
- [ ] No backend-specific runtime omission is silently accepted by semantic analysis.

**Verification:** I/O, JSON/CSV, process, concurrency, and full fixture runs on both backends.

**Files likely touched:** `crates/cremona_core/src/codegen/rust/io.rs`, `crates/cremona_core/src/codegen/rust/runtime.rs`, `crates/cremona_core/tests/codegen_rust.rs`.

**Estimated scope:** Large.

### Phase 3: Integrate, Bundle, and Switch the Default

#### Task 7: Route every compile command through the shared backend path

**Description:** Thread `BuildOpts` through build/run/watch/repl/eval/package/install/update and the fixture runner. Add `--backend` and `--emit` parsing/help. Namespace artifacts and cache keys by backend/target/profile/toolchain.

**Acceptance criteria:**
- [ ] All compilation commands default to Rust and accept explicit `--backend c11`.
- [ ] `build --emit asm` writes assembly and does not link; `run --emit asm` is a usage error.
- [ ] `test` and `test --doc` can run each backend.
- [ ] C11 and Rust outputs cannot reuse each other's cache entries; profile/target/toolchain changes invalidate the cache.
- [ ] `--backend` after the script `--` separator is passed to the program unchanged.

**Verification:** CLI integration tests for build/run/test/cache/argument forwarding; full fixture suite on both backends.

**Files likely touched:** `crates/cremona_cli/src/main.rs`, `crates/cremona_cli/src/toolchain.rs`, `crates/cremona_cli/tests/security.rs`.

**Estimated scope:** Large; implement only after Tasks 3–6 have working generators.

#### Task 8: Pin and stage the Rust toolchain

**Description:** Pin Rust 1.100.0 and add a repeatable staging script that copies its compiler/sysroot/LLVM libraries and notices. Keep developer PATH fallback separate from bundled release behavior.

**Acceptance criteria:**
- [ ] The staged directory contains the compiler, host standard library, LLVM/codegen libraries, and license notices required to compile a small Rust program.
- [ ] Developer builds can use `CREMONA_RUSTC`; packaged builds prefer the staged compiler and never download a toolchain.
- [ ] Missing/corrupt bundled toolchain produces a useful error; `CREMONA_RUSTC` remains available for development.

**Verification:** Staging smoke test with `rustc --version` and compile a minimal generated Rust file from the staged sysroot.

**Files likely touched:** `rust-toolchain.toml`, `.github/workflows/ci.yml`, `scripts/bundle-rust-toolchain.sh`, `crates/cremona_cli/build.rs`, `crates/cremona_cli/src/toolchain.rs`.

**Estimated scope:** Medium.

#### Task 9: Package the bundled compiler with Cremona releases

**Description:** Add a release archive layout and workflow that ships the Cremona executable with the staged Rust toolchain beside it.

**Acceptance criteria:**
- [ ] Archive contains `bin/cremona`, `lib/cremona/toolchains/x86_64-unknown-linux-gnu/`, and Rust license notices.
- [ ] Extracted release compiles a small Cremona program offline with PATH rustc removed.
- [ ] The user-program `cremona install <file>` and `cremona package <file>` semantics are unchanged.

**Verification:** Release archive extract-and-build smoke test on Ubuntu.

**Files likely touched:** `.github/workflows/release.yml`, `scripts/package-release.sh`, `scripts/bundle-rust-toolchain.sh`, `README.md`.

**Estimated scope:** Medium.

#### Task 10: Switch the default and document the supported contract

**Description:** After backend parity and bundle smoke tests pass, make Rust the default, document explicit C11 selection and assembly output, and update architecture documentation.

**Acceptance criteria:**
- [ ] No backend flag selects Rust for every build path.
- [ ] `--backend c11` still compiles checked-in fixtures.
- [ ] README commands, architecture diagram, target support, bundle contents, and linker prerequisite match implementation.
- [ ] Graphify is refreshed after source changes.

**Verification:** `cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo test --workspace`; `./target/debug/cremona test cremona-tests` and equivalent Rust/C11 runs; release-bundle smoke test.

**Files likely touched:** `crates/cremona_cli/src/main.rs`, `README.md`, `.github/workflows/ci.yml`, `crates/cremona_cli/tests/backend.rs`.

**Estimated scope:** Medium.

## Checkpoints

### Backend seam and toolchain

- [ ] Current C11 generator still compiles and passes existing tests.
- [ ] Rustc driver can compile hand-written generated Rust and emit `.s`.

### Rust backend parity

- [ ] All compile-pass and runtime fixtures pass on Rust and C11.
- [ ] Numeric, ownership, JSON/CSV, and system behavior have explicit parity coverage.

### Release cutover

- [ ] Bundled release compiles offline without a PATH rustc.
- [ ] Rust is the default across every compile command; C11 remains selectable.
- [ ] Build cache and assembly output work with both backends.

## Risks and Mitigations

| Risk | Impact | Mitigation |
|---|---|---|
| Rust borrow checking rejects code the Cremona ownership pass accepts | High | Emit from the checked ownership model; build backend fixtures early; use narrow `unsafe` only where semantics require it and document each use. |
| C11 runtime behavior is much larger than scalar codegen | High | Port by feature slices and use the existing fixture suite as the parity inventory; do not switch defaults until every current runtime fixture passes. |
| Rust integer/float behavior differs from current C flags | High | Define arithmetic semantics explicitly in generated helpers and test overflow, division, casts, NaN, signed zero, and FP contraction in both profiles. |
| Bundled compiler and LLVM enlarge releases | Medium | Measure the first minimal-profile bundle; exclude docs/components not needed at runtime after the smoke test proves the reduced package works. |
| `rustc` still needs a linker or platform SDK for executable output | Medium | Document the host linker/SDK requirement and test each release target. Bundle a linker/sysroot only if a supported platform cannot supply one. |
| Build cache returns an artifact produced by a different backend/toolchain | High | Include backend, target, profile/LTO, compiler version, and generated-source digest in the artifact identity. |

## Open Assumptions

- Initial bundled distribution target is Linux x86-64 because that is the only current CI platform.
- “Bundled compiler” means Cremona ships rustc and its matching Rust sysroot/LLVM runtime; it does not promise to ship every operating-system linker, SDK, or C runtime.
- The first Rust compiler version is pinned to the inspected CI baseline, Rust 1.100.0; upgrades are intentional changes with fixture and release-bundle verification.
