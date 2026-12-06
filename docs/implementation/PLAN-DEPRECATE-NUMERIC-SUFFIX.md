# Deprecate numeric literal suffixes

Status: **Phase 1 (deprecate) and Phase 2 (migrate the tree) shipped in
0.6.0; Phase 3 (remove) is pending and targets 0.7.0.**

## Motivation

`1i64` / `5i32` are readable to systems programmers but obscure to everyone
else, and `2.5f64` is pure noise (`Float64` is the only float type). The
blessed spellings are an annotation (`val n: Int64 = 1`) or an explicit cast
(`1 as Int64`). Suffixes are kept working for one minor release, then removed.

A suffix is *not* the same idea as a cast: the suffix types a literal, while
`as` is a runtime conversion that can truncate or saturate. The deprecation
therefore points users at typed bindings first and `as` second.

## Phase 1 — deprecate (done)

- `Token::IntSuffix(NumSuffix)` still lexes `i32`/`i64`/`f64`, but the parser
  now emits `W1006` on the suffix span (expression and pattern positions).
  - `i64` → "numeric suffix `i64` is deprecated"; help suggests
    `1 as Int64` or a typed binding.
  - `i32` → same with `Int32`.
  - `f64` → "the `f64` suffix is redundant"; help says drop it.
- Suffix casts carry `ExprKind::Cast { from_suffix: true, .. }` so they do
  **not** trigger the needless-cast lint `W1003`. `1i64` reports one warning,
  not two.
- Parse warnings travel on `Program.warnings`; `Crate::joint()` stamps each
  with its owning file, and the pipeline folds them into `Checked.warnings`.
  `mode exp` keeps its existing "warnings are errors" policy, so exp files
  must migrate immediately (documented behaviour).
- `cremona fix` rewrites each suffix in place:
  - `i64` → ` as Int64`
  - `i32` → ` as Int32`
  - `f64` → deleted
  A follow-up pass removes the resulting needless `as Int32` on literals that
  are already `Int32`, so `val b = 5i32` becomes `val b = 5`.
- Tests: `sugar_suffix_pins_types` (three W1006, no W1003),
  `sugar_suffix_exp_mode_denies`, `explicit_as_has_no_suffix_warning`, the
  `fix/suffix.cremona` rewrite corpus, and
  `compile-fail/sugar_suffix_deprecated.cremona` (mode exp).
- Docs: `README.md`, `PLAN-GAP-R.md`, `IMPLEMENTATION_STATUS.md`.

## Phase 2 — migrate the tree (done)

- `examples/showcase.cremona` now uses `1 as Int64`, `-1 as Int64`, and a
  plain `3.14159`.
- `cremona-tests/compile-pass/sugar_suffix.cremona` deliberately stays on
  suffixes: it proves the syntax is still accepted (with warnings) during the
  deprecation window.
- `cremona-tests/compile-fail/sugar_suffix_range.cremona` stays as the
  out-of-range check.

## Phase 3 — remove (pending, 0.7.0)

1. Delete `NumSuffix` and `Tok::IntSuffix` from `token.rs`.
2. In `lexer.rs`, turn recognised suffixes into a targeted `E0010`:
   "numeric literal suffixes were removed" with help `1 as Int64`,
   `1 as Int32`, or plain `2.5`.
3. Delete every `IntSuffix` branch in `parser.rs` (literal fold, float tail,
   pattern tail) and the `W1006` emitter.
4. Drop `from_suffix` from `ExprKind::Cast`.
5. Delete the `W1006` fix rule and its self-tests; replace
   `sugar_suffix_pins_types` with `sugar_suffix_removed_rejected` (E0010);
   update or delete `sugar_suffix.cremona`, `sugar_suffix_range.cremona`,
   `sugar_suffix_deprecated.cremona`, and `fix/suffix.cremona`.
6. Bump the workspace to `0.7.0` and update the docs above.

## Verification

```
cargo test --workspace
target/debug/cremona test cremona-tests --jobs 8
target/debug/cremona test --doc
```

`cargo fmt`/`cargo clippy` could not be run in this environment (components
not installed).
