# Task List: Rust Backend by Default

Ordered checklist for [plan.md](plan.md). Keep C11 as the working fallback until the full parity checkpoint passes.

## Phase 1: Backend contract

- [ ] **Task 1 — Backend API:** Add `Backend::{Rust,C11}`, preserve the current C emitter as an explicit C11 function, and make C-output tests select it explicitly. Verify with `cargo test -p cremona_core`.
- [ ] **Task 2 — Compiler driver:** Add Rust compiler resolution and compile/assembly paths; implement `--emit asm`; support `CREMONA_RUSTC` for development. Verify temporary Rust and C sources compile and emit `.s`.

## Phase 2: Rust code generation

- [ ] **Task 3 — Scalar and control flow:** Add Rust emitter modules for primitive values, functions, calls, branches, loops, returns, and printing. Add `crates/cremona_core/tests/codegen_rust.rs`; verify generated programs against focused fixtures.
- [ ] **Task 4 — Ownership and aggregates:** Add Rust mappings for moves/borrows/clones, user ADTs, generic types, strings, arrays, vectors, `Option`, and `Result`. Verify ownership and container fixtures on both backends.
- [ ] **Task 5 — Numeric and matrix runtime:** Port integer/float semantics and numeric, array, vector, and matrix operations. Verify edge cases and numerical fixtures on both backends.
- [ ] **Task 6 — I/O and system runtime:** Port formatting, JSON/CSV, file, argument, process, and concurrency helpers. Verify all corresponding fixtures on both backends.

## Phase 3: Integration and release

- [ ] **Task 7 — CLI integration:** Thread backend options through build/run/watch/repl/eval/package/install/update/test; namespace artifacts and cache entries. Verify CLI behavior and full fixture parity.
- [ ] **Task 8 — Stage rustc:** Pin Rust 1.100.0; add `scripts/bundle-rust-toolchain.sh` and toolchain lookup; verify the staged compiler works offline.
- [ ] **Task 9 — Package releases:** Add `scripts/package-release.sh` and `.github/workflows/release.yml`; verify the extracted release builds offline without PATH rustc.
- [ ] **Task 10 — Cut over:** Make Rust the default only after parity passes; retain `--backend c11`; update README and CI; run Graphify update after code changes.

## Checkpoints

- [ ] Backend seam works while C11 behavior is unchanged.
- [ ] Every existing compile-pass and runtime fixture passes on both backends.
- [ ] Bundled release works offline on the supported host target.
- [ ] Default Rust path, explicit C11 path, assembly emission, and cache separation are verified.
