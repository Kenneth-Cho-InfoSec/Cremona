# Implementing the two mega-concepts (COMPILER-FRICTION.md Section C)

Status: **implemented** (all slices S1-S7; scope notes inline). Implements Mega A (uniform bidirectional
elaboration: C3+C5+C4+C6) and Mega B (managed regions: C1+C2+C7)
from `COMPILER-FRICTION.md`, in dependency order. Each slice lands
only when the previous gates stay green.

Ground rules: `pub` signatures keep explicit `Read<>`/`Write<>`
(identity preserved); inference fills only inside bodies and at
call sites. No existing fixture may change meaning - only new
acceptances (programs that errored E0800/E0201/E0303 may now pass)
and the removal of error classes. Gates per slice:
`cargo build`, targeted tests, `cremona test` spot check; full
gates (`cargo test --workspace`, `cremona test`,
`cremona test --doc`) at the end. Baseline: 533 passed / 7 failed
fixtures, cargo green except pre-existing `inline_foreign`.

## Slice plan

### S1. Uniform blocks (C3) - retires B1, B2, B4
Parser/sema: allow `return`/`let-else` inside if/match arm blocks;
arm bodies are blocks (statements + optional tail), a trailing
call statement needs no `;`. Remove the value-branch E0800 class.
Fixtures: `uniform_blocks` (return inside if-arm, let-else inside
match arm, println arm without `;`).

### S2. Expected-type elaboration (C5) - retires B3, B5, B9, B10
Sema: propagate expected type into assignment RHS, return exprs,
and call args (constructors `Ok`/`Err`/`Some`/`None` elaborate
against it; bare `None`/`Missing` as values resolve via expected
type); accept `Int32` literals where `Int64` is expected; script
synthesized-main accepts a Unit tail (as exit 0).
Fixtures: `expected_ctor` (assign/return/call-arg constructors,
bare `None` value), `script_unit_tail` exit pin.

### S3. Boundary inference (C4) - retires B12, B13
Sema/ownership: (a) assigned locals upgrade `Read`->`Write`
(locals only; params/globals stay strict); (b) `&mut T` accepted
where `&T` expected (downgrade); (c) forwarding a `&mut` param to
a `&mut`-param callee reborrows instead of moving (by-value params
still move - `file_close` semantics preserved).
Fixtures: `infer_write_local`, `reborrow_forward`.

### S4. Named-function values (C6, explicit-type form) - retires B7, most of B6
Parser: fn-type syntax `(A) -> B` as a parameter type (internal
`Ty::Fn`, never required to be written for the *argument* - named
fns pass by name). Sema: calling an fn-typed param; passing a
named fn checks its signature against the fn type. Codegen:
fn-pointer parameters in C signatures, indirect calls, named-fn
symbol materialization (reusing `functional_sym`).
Fixtures: `fn_value_apply` (user combinator over named fns),
`with_context_generic` shape via fn param (map_err rebuilt on it).

### S5. Conventional destroy hooks (C2) - retires B16 (with S6)
Codegen: `emit_destroy` for struct types calls `<module>::destroy`
when a `destroy(&self)`/`destroy(&mut self)` function exists for
that struct, before field drops. `TcpStream` gains
`pub fun destroy(s: &TcpStream)` in `std.net`.
Fixtures: `destroy_hook` (custom struct, block-scope exit),
plus existing net fixtures unchanged.

### S6. Managed-region slices (C1 subset) - retires B14, B15
Ownership: (a) borrowed temporaries materialize to statement
scope instead of E0303; (b) return-loan summaries: functions whose
body returns `param.view(..)` or a param reference record
(root-param -> result) summaries; callers create the loan on the
actual argument root. This makes wrapper functions like the old
`mmap_view` sound instead of banned.
Fixtures: `temp_borrow` (`&vec![...]`/`&path_of(..)` args pass),
`loan_return` (wrapper-returned view tracked; move-under-loan
still E0301 - compile-fail pin).

### S7. Inferred effect grades (C7) - principled B17 gating, noalloc grounding
Sema: bottom-up per-function effect sets {io, net, alloc} from
builtin tags + call graph (specialized fns per instantiation).
Uses: `--hermetic` also rejects when the entry set contains
io/net (existing per-builtin gates kept); `noalloc` annotation
checked against inferred `alloc` (already the E0703 behaviour,
now data-driven). Exposed in `Checked` for tooling/tests.
Tests: front_end assertions on inferred sets for sample programs.

### Scope notes on what shipped vs the brainstorm

- C6 shipped as explicit fn types, not signature inference: writing
  `(A) -> B` once in a combinator's signature is the remaining
  syntax cost; argument *values* are still just bare names.
- C1 shipped as its lexical subset (materialized temporaries +
  return-loan summaries + destroy cleanup), not full Tofte-style
  region inference over all allocations.
- B11 (derived `clone` for `Result`/`Option`) not done - small
  follow-up, independent of these slices.

### Library simplification pass (2026-12-12)

Applied the shipped concepts to the stdlib: WAV parser collapsed
from sequential-if + opt-helper dances to uniform if/else-if with
let-else (opt helpers deleted), `cursor_read_u32_le` deduplicated
onto `cursor_read_u32_at`, `with_context_s/i` simplified to direct
match returns (arm expected-type elaboration), http port-flag and
read-loop flag dances replaced by let-else/break, explicit
`tcp_close` in http removed (destroy hook closes at scope exit).
Stdlib: 20088 -> 20036 lines (-52) this pass, suite unchanged.
Deliberately not done: mass `Write<>` annotation stripping (saves
characters, not lines, and risks `&mut`-borrow sites), generic
combinator rewrites of the `parse_*_col` family (needs true
generics, not just fn values).

### Explicitly not in this plan
- Full Tofte-style region inference / region-polymorphic APIs (S6
  ships the lexical subset: materialized temporaries + return
  summaries; full inference stays a research follow-up).
- Full generics `<T>` (S4 specialization covers combinators).
- TLS builtin (B17) - needs libssl linking, separate decision.
- Registry refactor (B18) - engineering follow-up.
- Derived `clone` for `Result`/`Option` (B11) - small sema/codegen
  method addition; do it in S2 if free, else note as leftover.

## Progress

- [x] S1 Uniform blocks (E0800 branch-return class removed; return_nested_value_branch moved to compile-pass)
- [x] S2 Expected-type elaboration (ctor expected at assign/call-arg/payload, bare None via expected, Int32 literal acceptance, main Unit tail)
- [x] S3 Boundary inference (local Write upgrade on assignment; &mut->& downgrade; &mut forwarding reborrows; &mut borrow of Read local still errors by design)
- [x] S4 Named-function values (Ty::Fn params, calling fn params, named-fn args vs expected Fn type; fn-value locals; returning Fn rejected E0801)
- [x] S5 Conventional destroy hooks (`destroy(&self)` by convention; hooked structs move-only via `is_copy_ty` hooked set, fd=-1 poison for moved slots; TcpStream/TcpListener hooked)
- [x] S6 Temporaries + return-loan summaries (call-arg temporary borrows gated on non-reference results; view/param-return summaries in ownership; mmap_view wrapper restored and sound)
- [x] S7 Inferred effect grades (`Checked::fn_effects` fixpoint over call graph; hermetic entry check in pipeline both paths; per-builtin gates retained)
