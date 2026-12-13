# Compiler friction - library-resolvable vs compiler/syntax changes

Status: **Section A done; Section B addressed by PLAN-MEGA-CONCEPTS
(S1-S7 implemented)** except: full generics (B6, partially via
call-site fn values), TLS builtin (B17), registry refactor (B18),
derived clone (B11), and full region inference (C1 research item). Friction points encountered while
building the file/audio plan (`PLAN-FILE-AUDIO.md`) and the webscraper
example, split by where the proper fix lives. Fixed items are omitted.

## A. Resolvable by adding library code (`.cremona` only)

1. **No `<<` operator** - `shl`/`shr` helpers in `std::bit` over the
   existing `bit_lshift` builtin resolve the capability (operator
   sugar itself would be syntax).
2. **Double-close is runtime `Err`, not compile error** - change
   stdlib `file_close` to take `FileHandle` **by value** (move), so a
   second close is use-after-move at compile time.
3. **No string find/split in core** - add `str_find`/`split_once`/
   `split` to `std::str` (hand-rolled O(n·m) slice-compare loops are
   the current workaround).
4. **No iterator over `TcpStream`** - `TcpLineReader`/chunk reader in
   `std::net`, same pattern as the file `LineReader`.
5. **No SHA-256 exposed to Cremona code** (`sha256.rs` exists in
   core; only FNV-1a `hash_str` is reachable) - pure-Cremona SHA-256
   in a new `std.hash` over `bit_*` builtins (correct, slower than a
   builtin).
6. **Hand-rolled HTTP (chunked transfer, redirects)** - `std.http`
   module: dechunking + redirect-following over `std.net`.
7. **Stdlib emits W1003 "needless `as`" warnings on itself** - clean
   the `0 as Int64`-style literals out of stdlib sources.
8. **Mixed old/new dialect in stdlib** (`fun`/`&mut` vs
   `func`/`Write<>`/`Reference<>`) - **done**: whole stdlib migrated
   via `cremona fmt` (which needed the `vec![]` bang fix in
   `fmt.rs`); 0 old-style declarations remain.

## B. Needs compiler or syntax change

1. **`return` inside `if`/`match` value-branches is E0800** -
   parser/sema should allow diverging returns in branch blocks.
2. **`let-else` inside branches hits the same E0800** - same fix as 1.
3. **`None -> None` parses the value `None` as a variable (E0401)** -
   parser should recognise `None`/`Some` constructors in value
   position in match arms.
4. **`println` match arms need a trailing `;`** - parser
   statement/expression disambiguation in arms.
5. **Script-mode synthesized `main -> Int32` forces a trailing
   `return 0;`** - sema synthesized-main typing should accept a
   Unit tail.
6. **Generic functions are E0800** - language generics (deliberate
   deferral; forced concrete `with_context_s/i` variants).
7. **Function-typed parameters are E0800** (tuple types unsupported) -
   fn types/closures; only compiler builtins (`split_apply`,
   `process_blocks`) accept named functions today.
8. **`const` items are E0800** - syntax for constant declarations
   (`pi()` helper is the workaround).
9. **Literals default to `Int32` in builtin-arg position**
   (`8192` rejected where `Int64` expected) - sema should accept
   `Int32` where `Int64` is expected (precedent exists in the
   `FileHandle.write_at` check).
10. **`Ok`/`Err` get an expected type only from annotations/returns,
    not assignment** (`out = Ok(v)` fails even with `out` annotated) -
    sema expected-type propagation into assignment RHS.
11. **`Result`/`Option` have no `clone()` method** - sema+codegen
    core-type method addition (libraries cannot add methods to core
    types).
12. **`Write<>` inference is inconsistent** - `var i = 0` infers
    `Write`, `var end = s.len()` infers `Read` then errors E0205 on
    assignment. Infer `Write` for assigned non-escaping locals
    (soundness-neutral; API-surface `Write<>` stays explicit - it is
    the permission declaration the borrow checker enforces).
13. **No reborrow coercion** - `&mut T` won't pass where `&T` is
    expected, and forwarding a `&mut` param to another
    `&mut`-taking helper moves it. Sema/ownership reborrow for
    mutable references.
14. **Cannot borrow temporaries (E0303)** - `&vec![...]`,
    `&path_of(...)` in call args must be bound to `var` first. Sema
    should auto-materialize borrowed temporaries at call sites.
15. **Loans don't propagate through wrapper-function returns** - a
    `mmap_view(&f, …)` wrapper returned an untracked (unsound) view;
    only the direct `f.view(…)` method is loan-tracked. Ownership
    loan propagation through calls/returns.
16. **User structs can't define drop behavior** - stdlib
    `TcpStream { fd }` leaks its fd if `tcp_close` is forgotten,
    while core `FileHandle` closes at scope exit. Language drop
    protocol for user types.
17. **No TLS connect** (`tls_ssl_read/write` exist, nothing to
    handshake with, so https is impossible) - compiler `tls_connect`
    builtin + libssl link flags.
18. **Adding a core type touches 4-5 separate match sites** (`cty`,
    `drop_call`, `clone_call`, `emit_destroy`, `emit_poison`,
    `poison_text`) that silently diverge - codegen refactor to a
    single type-registry table. (Bitten twice: `v_drop_FileHandle_`
    trailing-underscore call from `emit_destroy`, and the missing
    `poison_text` arms behind the `Bytes` double-free.)

## C. Novel concepts (brainstorm, 2026-12-10)

Goal: concepts not taken wholesale from another language, each retiring
several Section B items at once and *reducing* syntax the programmer
writes. Prior art is credited per concept; the novelty claimed is the
packaging for Cremona (constraints: monomorphic, single-TU,
deterministic freeing, `Read<>`/`Write<>` as public identity).

### C1. Inferred regions (invisible resource scopes)

One region per lexical scope, created by the compiler, never written
in source. Every owned resource (buffer, file handle, mapping,
temporary) is assigned to the innermost enclosing region by
inference; region exit runs the cleanup queue in reverse order.
Views carry their region invisibly in their type: returning a view
extends its region to the caller's frame instead of erroring
(Cyclone-style local inference, but regions are only for *resources*,
not all heap values, and are purely lexical - no effect system, no
region variables in syntax).

Prior art: Tofte-Talpin region inference (ML Kit), Cyclone stack/
lexical regions. Novel here: regions are unnameable and inferred
lexically; combined with C2 they replace drop protocols entirely.

Retires: B14 (temporaries live in the current region, so borrowing
them is legal - no manual bind-first ceremony), B15 (views escaping
through returns extend their region instead of becoming untracked),
B16 (region exit is the drop mechanism), and the deferred
`defer`/`errdefer` idea (cleanup on early return/break/continue is
region exit, already how Cremona freeing works).

Syntax impact: negative - removes the need for `defer`, drop impls,
lifetime/region annotations, and temporary-binding workarounds.
No new keywords.

### C2. Conventional hooks (structural cleanup protocol)

If a struct defines a method with a conventional shape -
`fun close(&self)` / `fun destroy(&self)` - region exit (C1) calls
it, in reverse construction order, with the same guarantees core
types get. No trait, no `impl` block, no protocol declaration:
the hook is recognised from the method signature alone, once, at
struct definition. (Core types keep their intrinsic drops; user
types opt in by naming.)

Prior art: Go `io.Closer`, Python `__exit__`, Lua `__gc` - all
runtime-dispatched conventions. Novel here: statically checked,
region-ordered, and zero-syntax; combined with C1 it gives every
user struct the `FileHandle` treatment (e.g. `TcpStream` closes at
scope exit) without a drop-trait.

Retires: B16 (with C1). Syntax impact: zero new syntax.

### C3. Uniform blocks (one block form everywhere)

Every block is a statement list with an optional tail expression.
`return`, `break`, `continue`, and `let-else` are legal in any
nested block; a trailing call statement needs no `;` because
position alone distinguishes tail-value from statement. There is
no value-branch/statement-branch distinction left in the grammar -
the E0800 class disappears by construction, and the parser gets
simpler (one block parser instead of two modes).

Prior art: Rust blocks are expressions (returns inside arms are
fiddly there too); Go blocks are statements only. Cremona's hybrid
- statement lists that may diverge and may end in a value - is the
combination neither does.

Retires: B1, B2, B4, and most of B5 (script tail). Syntax impact:
strictly subtractive (one optional semicolon rule and one error
class deleted).

### C4. Boundary-only permissions (inference inside, declaration at the API)

`Read<>`/`Write<>` stay exactly where they carry identity: public
signatures. Inside function bodies (and for non-`pub` functions),
permissions and ownership modes are *inferred* from uses: assigned
locals become `Write`, params are borrowed/consumed/mut-borrowed
per call-site analysis, the compiler inserts reborrows when
forwarding `&mut`, and auto-materializes borrowed temporaries
(C1 regions make that sound). `pub` signatures remain fully
explicit - inference never crosses the module boundary, so the
grep-able mutation surface of the public API is unchanged.

Prior art: Swift SE-0377 (`borrowing`/`consuming`/`inout` must be
written); Vale ownership inference; Rust lifetime elision.
Novel here: inference is scoped by visibility - the annotation
burden lives only where it documents an API contract.

Retires: B12 (local `Write<>` inference, consistent for all
initializer shapes), B13 (reborrow insertion), B14 (temporary
materialization, jointly with C1), B15 partially (view returns
inferred with C1). Syntax impact: most `Write<>` annotations and
all `&mut`-forwarding workarounds (by-value `Cursor` etc.) vanish
from bodies.

### C5. Expected-type elaboration everywhere (bidirectional completion)

Carry the expected type into every position that has one today only
in some: assignment RHS, call arguments, match/switch arms, return
tails, script body. Constructors (`Ok`/`Err`/`Some`/`None`),
literals, and empty collections then elaborate against the context
instead of failing for lack of one. Permissions flow the same way:
an expected `Write` context elaborates the expression as mutable.

Prior art: standard bidirectional typing (Pierce et al.) - the
least novel concept here, and deliberately so: it is the cheapest
to adopt because Cremona sema already synthesizes in most positions.
Net-new part: applying it uniformly to *permissions and ownership
modes*, not just types, so one elaboration pass serves C4.

Retires: B3 (`None` as a value knows its `Option` type), B5
(script tail elaborates against expected `Int32`), B9 (literal
typing from expected type), B10 (`Ok` in assignment). Syntax
impact: zero new syntax; removes `as Int64` suffix needs and
annotated-binding workarounds.

### C6. Call-site specialization of named functions (fn values without fn types)

User code may pass a *named* function as an argument. No
function-type syntax and no `<T>` type parameters are ever written:
the callee's signature is inferred from the argument types at each
call site and the body is instantiated (monomorphized) per distinct
signature - the mechanism `split_apply`/`process_blocks` already
use internally, generalized to user code. No lambdas/closures.

Prior art: C++ templates / Rust generics instantiate per call site
too, but both require writing type parameters. Novel here:
specialization with *no* instantiation syntax at all; inference is
decidable because operands are named functions with concrete
bodies (no higher-order unification over anonymous expressions).

Retires: B7 (fn params), and the practical majority of B6
(combinators like a generic `with_context`/`map_err`/`apply`
become writable without type parameters; full generics remain
deferred for recursive/Adt-polymorphic cases).
Syntax impact: negative - no `<T>`, no fn-type grammar.

### C7. Inferred effect grades (concrete, unwritten, handler-free)

Every function gets a compiler-inferred effect set from
{`io`, `net`, `alloc`} computed bottom-up - never annotated.
`noalloc` becomes *checked absence of `alloc`* (declaring it stays
as documentation/assertion); `--hermetic` becomes "entry effect set
must not contain `io`/`net`" instead of a fragile name deny-list;
resource cleanup on scope exit is the deep-finalization handler
the compiler already synthesizes for regions (C1). No effect rows,
no handler syntax, no row variables - sets are concrete per
function because Cremona has no generics (C6 specialization keeps
them concrete per instantiation).

Prior art: Koka algebraic effects (inferred rows, deep
finalization for resources, MSR-TR-2018-10) - but Koka writes rows
in polymorphic signatures. Novel here: inference-only, concrete
sets, zero surface syntax.

Retires: the principled half of B17 (`tls_connect` would enter as
an `io`-effect builtin behind the same gate; the builtin itself
still needs libssl linking - no concept conjures that), and the
deny-list fragility behind several builtin gates. Syntax impact:
negative (`noalloc` becomes optional).

### Deliberately not concepts

- **B17 TLS connect**: needs a libssl builtin + link flags. C7 makes
  it safe to add, but no type/ownership concept substitutes for the
  builtin.
- **B18 registry refactor**: engineering, not language design - one
  declarative table generating the `cty`/`drop`/`clone`/`poison`
  matches. (C1/C2 shrink the need: core types become the only
  intrinsically-handled ones.)
- **B11 `Result`/`Option` clone**: small derived-method addition
  (compiler derives `clone` for builtin generics from payloads,
  as it already does drop) - a fix, not a concept.
- **B8 `const`**: covered by existing `global var` + C5 expected
  types; a `const` keyword is optional sugar, not a concept.

### Mapping (concept -> friction items retired)

| Concept | B1 | B2 | B3 | B4 | B5 | B6 | B7 | B8 | B9 | B10 | B11 | B12 | B13 | B14 | B15 | B16 | B17 | B18 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| C1 Inferred regions | | | | | | | | | | | | | | X | X | X | | |
| C2 Conventional hooks | | | | | | | | | | | | | | | | X | | |
| C3 Uniform blocks | X | X | | X | ~ | | | | | | | | | | | | | |
| C4 Boundary inference | | | | | | | | | | | | X | X | X | ~ | | | |
| C5 Expected-type elaboration | | | X | | X | | | ~ | X | X | | | | | | | | |
| C6 Call-site specialization | | | | | | ~ | X | | | | | | | | | | | |
| C7 Inferred effect grades | | | | | | | | | | | | | | | | ~* | |

~ = partial. *B17 only the gating half; the builtin remains.

### Recommended adoption order

1. **C5** (expected-type elaboration) - cheapest, mostly sema-local,
   retires B3/B5/B9/B10 and unblocks C4.
2. **C3** (uniform blocks) - parser/sema restructure, deletes an
   error class; retires B1/B2/B4.
3. **C4** (boundary inference) - needs C5's expected-type plumbing
   for ownership modes; retires B12/B13 (+B14 with C1).
4. **C6** (call-site specialization) - generalizes the existing
   builtin-kernel machinery to user functions; retires B7, most
   practical B6.
5. **C1+C2** (inferred regions + conventional hooks) - the largest
   ownership change; retires B14/B15/B16 properly and makes
   temporaries/views/drop uniform. Do after C4 stabilizes.
6. **C7** (inferred effect grades) - last; re-grounds `noalloc` and
   `--hermetic` on C4's per-function analysis. No syntax either way.

### Risks

- C4/C6 inference errors must name the constraint that failed
  (expected-type errors are historically cryptic); budget for
  diagnostic quality from the start.
- C1 region extension through returns must stay lexical - the
  moment regions can escape dynamically, inference stops being
  decidable. Keep regions scope-bound only.
- C6 specialization can blow up instantiation count on generic
  combinators over many types; cap and report like C++ templates.
- C3 touches every block in every fixture - land it with the
  largest test pass of the six.

## D. Similar concepts in other languages (2026-12-10)

What to learn from each, mapped to the mega-concepts in Section C.
(A = uniform bidirectional elaboration, B = managed regions.)

### For A (elaboration / inference)

- **OxCaml modes (Jane Street, in production; Lorenzen et al.,
  "Oxidizing OCaml with Modal Memory Management", and the 2026
  "Modes as Skew-Semirings" bidirectional mode-inference paper).**
  Ownership/locality modes (`@unique`, `@local`, `@once`) are
  *fully inferred*, backwards-compatible with a huge legacy OCaml
  codebase, and there is a published bidirectional inference
  algorithm. The motivating example is ours: after a shared `read`,
  a file could no longer be `close`d uniquely - fixed by adding a
  *locality* axis (borrow ends at last use), which is exactly
  Cremona's loan-liveness model. Learn: inference-first modes at
  production scale work; locality (last-use) is the right extra
  axis beyond unique/shared. Cremona mapping: C4's boundary inference
  has a deployed existence proof; keep public signatures annotated
  (OxCaml defaults modes to weakest when unwritten - Cremona
  inverts that at `pub` boundaries only).

- **Swift borrowing/consuming/inout (SE-0377) + inferred borrowing
  in patterns (SE-0432).** Ownership modifiers are explicit
  (`borrowing`/`consuming`/`inout`), but SE-0432 infers borrowing
  inside `switch` bindings automatically - precedent for C5-style
  elaboration in arms (our B3/B4 fixes). Also: noncopyable types
  with `deinit` model `FileHandle` almost exactly (a `consuming`
  method hands the fd back, deinit closes, double-close
  impossible). Learn: explicit modifiers are annotation-heavy in
  practice - that heaviness is the motivation for C4 inference;
  inferred borrowing in patterns is proven acceptable to users.

- **Swift lifetime dependencies (`@_lifetime(borrow self)`,
  `Span`/`MutableSpan`, `~Escapable`, SE-0447/0456/0467).** Swift
  solved B15 (views returned from functions) with explicit lifetime
  annotations on getters plus non-escapable view types that may not
  be stored. Learn: the annotation route works and ships, but it
  adds a second annotation language; C1 region inference aims to
  delete exactly that annotation. Also a policy choice to copy
  consciously: Swift *forbids* escaping views, Cremona C1 would
  *extend* regions on return - extension is friendlier, forbidding
  is simpler to reason about.

- **Idris 2 quantitative types (QTT).** Binder quantities
  `0` (erased/compile-time), `1` (linear, used exactly once),
  unrestricted. `1` is the formal version of by-value `file_close`;
  `0` is what type arguments and constants effectively are.
  Learn: quantities on binders are again explicit syntax; Cremona
  C4 infers the same information at boundaries instead. Idris 2
  also shows linear continuations can type resource *protocols*
  (open/read/close state machines) - a possible later use for
  `FileHandle` statemaching if C1 regions alone feel too weak.

- **Vale (ownership + generics inference).** Vale's headline is
  inferring ownership/mutability and type parameters from usage
  where Rust makes you write them. Learn: inference-first is a
  viable language identity, and its known pain point is inference
  error quality - budget for diagnostics (Section C risks).

- **Roc (purity inference + 100% type inference).** Roc infers
  types everywhere (most general principal types) and *purity*
  bottom-up, so side-effecting functions are known without
  annotations - direct precedent for C7 inferred effect grades
  and for C5's "elaboration everywhere" ergonomics.

- **F# units of measure (measure inference).** Measures are type
  variables solved by unification (`float<_>`), similar in spirit
  to Cremona's `@unit` checking. Noted for completeness: Cremona's
  units are already inference-flavoured; no change implied.

### For B (regions / resources / cleanup)

- **ML Kit + Cyclone (Tofte-Talpin region inference).** The
  original: stack-of-regions, allocation/deallocation points
  inferred by type-and-effect analysis; Cyclone adds local
  inference + default region annotations to cut annotation burden
  ("programmers can write reusable functions without restricting
  callers"). Learn: inference of points is proven; Cyclone's
  defaults/local-inference balance is the template for C1's
  invisible regions. Caution from the retrospective: objects whose
  lifetimes couldn't be determined fell back to a GC'd global
  region - Cremona has no GC fallback, so C1 must be lexical-only
  (scope-bound), which is the decidable subset.

- **Roc platforms + per-request regions.** Roc platforms own
  memory policy; a webserver platform puts each request's
  allocations in one region freed in one operation. Learn:
  region-per-unit-of-work is a proven modern pattern (maps to
  Cremona region-per-scope/per-connection); also the known cost -
  short-lived allocations leak until region end - which Cremona's
  deterministic per-scope freeing already mitigates.

- **Racket custodians.** A custodian is a hierarchical resource
  manager: subordinate custodians cascade on `shutdown-all`,
  per-connection custodians scope ports/threads/memory quotas
  (`custodian-limit-memory`). Learn: hierarchy + quotas are the
  two features lexical regions alone don't give you if Cremona
  ever needs per-connection/per-request resource caps - nested
  regions are the static analogue. Caution: custodian shutdown
  callbacks run in atomic mode and must not do async IO - the
  deep-finalization constraint Koka also documents; C2 hooks must
  stay synchronous and non-blocking for the same reason.

- **Ada controlled types + scoped pools.** `Controlled`/
  `Limited_Controlled` types get `Initialize`/`Finalize` called
  automatically at scope exit (including exceptional paths);
  storage pools are destroyed when their type goes out of scope;
  `declare` blocks are lexical regions. This is C2's hook idea
  with 40 years of production use, and its ceremony is the lesson:
  derivation syntax (`new ... with private`, private-part
  overrides) is heavy - Cremona's convention-by-name hook removes
  exactly that ceremony. Ada subpools also validate nested regions
  with marks (C1 nesting).

- **ATS viewtypes.** A linear type is literally `(view | type)` -
  the loan is *in the type*, and dereferencing requires the view
  proof (buffer overrun impossible even with pointer arithmetic).
  Learn: B15's in-type solution exists and is fully general, at
  maximal annotation/proof cost. Cremona C1 keeps the region in
  the type but invisible and inferred - same guarantee shape,
  none of the proof-term syntax.

- **Koka deep finalization (MSR-TR-2018-10).** Resource-safety
  handlers that finalize on *every* exit path (normal, exceptional,
  handler-resumed). Learn: cleanup correctness is path-completeness;
  Cremona's existing flush-on-diverge machinery (return/break/
  continue/`?`) is the same discipline - C1/C2 must hook into it,
  not parallel it.

- **Anti-patterns to not copy:** Go `runtime.SetFinalizer`
  (GC-timed, resurrection-prone - cleanup timing must stay
  deterministic); Python `__del__` (same timing problem);
  Rust's still-open Polonius problem (loan-through-return has
  resisted a decade of work in a borrow-checker design - validates
  keeping Cremona's regions lexical and simple rather than
  flow-general).
