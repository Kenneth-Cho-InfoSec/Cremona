# Eliminate the reasons to reach for `unsafe`

Status: **in progress.** This document turns the Reddit complaint
survey into a concrete compiler/runtime/stdlib work plan. Every item names the
file, function, AST node, and runtime helper it changes, plus the test fixture
that proves it.

## Progress (implemented)

- **Phase 0.1/0.2/0.3** `unsafe safety "..."` clause: `UnsafeBlock { safety }`,
  `InlineAsm.safety`, `InlineForeign.safety`, `ForeignItem.safety`; bare
  `unsafe` earns **W1007** (`mode exp` promotes it; E0011 planned); new
  `audit.rs::walk_program`, `Checked.unsafe_sites`, `--deny-unsafe`
  (**E0012**, `CREMONA_DENY_UNSAFE`), `cremona unsafe-audit [--json]`.
- **Phase 8 FFI (partial, expanded)**: Phase 0 `safety`/audit/`--deny-unsafe` done; declarative `foreign "C" { fun ...; }` supported (`ForeignDecl`, extern, type-checked, `symbol`/`safety` parsed). `std::mmap` has safe-by-copy `MappedFile`/`mmap_open`/`mmap_slice`. `stdlib/os.cremona` (`os_name/os_arch/cpu_count/home_dir/temp_dir`) and `stdlib/time.cremona` (`now_unix/monotonic_ns/sleep_ms`) added as safe wrappers over new sys_* runtime helpers. Not: ABI-safety hardening beyond current checks, raw zero-copy mmap view, richer `std::ffi`.
- **Phase 4 `Bytes` (partial, expanded)**: `Ty::Generic "Bytes"` (arity 0, non-Copy, `VStr` C reuse), checked readers (`get`/`u8`/`u16_le`/`u32_le`/`u64_le`/`i32_le`/`i64_le`/`f32_le`/`f64_le`, legacy `le_*`), bounds-checked `write_u8/u16_le/u32_le/u64_le` and `slice`/`to_string` (UTF-8 validated). `String::bytes`/`chars`/`char_len`/`char_slice` and `String::from_bytes(&Bytes) -> Result<String,String>`. Numeric `Vec<Int32|Int64|Float64>::to_bytes_le()` / `Vec<...>::from_bytes_le(&Bytes)`. No separate `VBytes`/`LNode`/`ByteWriter` type (reuses `VStr` buffer).
- **Phase 3 `Map<K,V>` (expanded)**: `resolve_ty` accepts `("Map", 2)`, key `K` in `String|Int64`, value `V` any non-ref type; `Map` never Copy. Generic `VMap<K,V>` layout/runtime emitted per instantiation (open-addressed, linear probing, insertion-ordered keys/vals) with `len/contains/get/get_or_insert/insert/remove/take/keys/values/clear/update`. Typed `Map<K,V>::new()` supported; untyped `Map::new()`/`StringIndex::new()` keep legacy `StringIndex` (W1008 deprecation warning on `StringIndex` type name).
- **Phase 2 `Arena<T>`+`Idx<T>`: `resolve_ty ("Arena",1)/("Idx",1)`, `is_copy_ty` (`Idx` Copy, `Arena` not), `record_ty`, `Arena<int...>::new`, `check_arena_method` (`alloc,get,set,update,free,is_valid,len,clear,iter`) + `check_idx_method` (`slot,generation`), `nominal_deps` breaks cycles through `Idx`, `LNode::Arena/Idx`, `emit_arena_layout`, `emit_idx_layout`, `emit_arena_fns`, `v_drop/v_clone_Arena_*`, `va_*` runtime; `stdlib/graph.cremona` (`std::graph`); fixtures `arena_basic`, `arena_selfref`.
- **Phase 1** safe `Vec` verbs: `swap`, `get2`, `set2`, `extend_from_slice`,
  `truncate`, `clear`, `insert`, `remove`, `swap_remove`, `indices`, `chunks`,
  `windows`, `binary_search`, `retain`; numeric-literal pinning for element
  args; `fixture vec_safe_apis`. (`map2_inplace`/`Pair` deferred.)
- **Phase 5** safe globals: `global val/var NAME: T = init;`, contextual
  `global`, entry-module + Copy-type only, `GlobalDecl`, `Item::Global`,
  `Checked.globals`, static `g_<name>` + `cremona_init_globals()` before
  `main`, **E0205** on `global val` assign, **E0201** on owned globals;
  fixtures `global_basic`, `global_val_assign`, `global_owned`.
- **Phase 6** bounds-check elision for `for i in 0..v.len()` with a
  conservative `block_can_mutate`/shadow scan; `0` literal pinned to the other
  bound's integer type; `BoundsProof`, `emit_index_offset` skips the check;
  fixture `bounds_elision`.

- **Phase 9.1** CFG loan liveness: `Cfg`/`BasicBlock`/`Term`, `build_cfg`,
  `live_in_out` backward dataflow, and a `flow()` pre-pass that numbers every
  statement (including expression-level blocks) into distinct points with
  per-point `gen`/`kill`. `Loan.end` is gone: a loan now carries
  `live_out: HashSet<usize>` and `loan_live_at(block)` consults it
  (`usize::MAX` = escaped loan). The CFG edges are a conservative source-order
  chain (branches/loops are not split), so precision matches the old linear
  `last_use` while the bookkeeping is a real dataflow. Unit tests in
  `ownership.rs`.
- **Phase 9.3 (partial)** `Pair::new`, `Pair::get2` (`Option<Pair<T>>`,
  bounds-checked `vvec_*_get2pair`), `Pair::first`/`second`, `VPair_*` layout,
  `LNode::Pair`. `Pair` is copy-out (no view), so no `LoanKind::View`;
  `BytesView` is not implemented.

- **Phase 9.2** `cremona explain <code>` prints an actionable short description
  for E0011/E0012/E0201/E0205/E0301/E0302/E0303/E0401/E0701/W1006/W1007; the
  E0302 help now points at `v.swap(i, j)` / `v.set2(i, j, a, b)`.

Remaining (updated): `BytesView` (Phase 9.3) implemented as a non-owning zero-copy view (`Bytes::view`) with ownership loan tracking on the source bytes (shared loan). Raw zero-copy mmap view is intentionally not exposed as a safe Cremona API (plan: stays behind unsafe rust); safe-by-copy `mmap_open`/`mmap_slice` provided. `StringIndex` remains a deprecated name (W1008) for compat; migration path is `Map<String,Int64>` (alias/removal deferred to avoid breakage). `VBytes` C struct name declared; `Bytes` remains VStr-backed layout-compatible.

## Goal

Make the *safe* spelling the *obvious* spelling for every `unsafe` pattern that
is not inherently outside the language. `unsafe` should survive only at the
operating-system / FFI / inline-assembly / hardware boundary, behind a typed,
audited seam.

## Ground rules

1. **No references in generic arguments.** `resolve_ty` rejects `Vec<&mut T>`
   today (`sema.rs:1301`). Every new abstraction below is therefore a *value*
   type with checked operations, not a wrapper around `&mut`.
2. **Reads copy, writes are places.** This is already the `Vec` model
   (`codegen.rs:5931` copies out; `codegen.rs:5416` writes a slot). New
   containers follow it.
3. **Handles, not addresses.** Where Rust reaches for `Rc<RefCell>` / `Pin` /
   raw pointers, Cremona uses `Idx<T>` (generational index) or a checked
   `Pair<T>`.
4. **No new `unsafe` in application code.** New stdlib modules may contain
   `unsafe rust` blocks, but each carries a `safety "..."` clause and is
   covered by `cremona unsafe-audit`.
5. **Semantics first, speed second.** The copy-based APIs ship first; zero-copy
   variants (`Pair<T>`, borrowed `Bytes`) are opt-in follow-ups with explicit
   borrow tracking.

## Complaint → change matrix

| # | Reddit complaint | Rust workaround | Cremona change | Phase |
|---|---|---|---|---|
| 1 | Two mutable `Vec` elements (`lzr316`, `3jxe4z`, `16uae9c`) | `split_at_mut`, `get_many_mut`, raw pointers | `Vec::get2`, `set2`, `swap`, `map2_inplace`, later `Pair<T>` | 1 |
| 2 | Get-or-create / map entry (`wbacbf`, `h846cq`) | `Entry`, restructure, raw pointer | `Map<K,V>` with `get_or_insert` / `update` returning values | 3 |
| 3 | Self-referential structs, lists, trees, graphs (`dymc8f`, `1ekb0vp`, `1epx94f`, `5je7vk`, `gvdnxx`, `ys8rqx`) | `Rc<RefCell>`, `Pin`, arena crate | `Arena<T>` + `Idx<T>` builtins, `std::graph` | 2 |
| 4 | Bounds checks / `get_unchecked` / `set_len` (`bsvup3`, `10edmjf`, `13v7r8o`, `14b2ltb`) | `unsafe { *v.get_unchecked(i) }`, `MaybeUninit` | Iteration APIs, `reserve`/`resize`/`extend_from_slice`, canonical-loop check elision | 1, 6 |
| 5 | `transmute` / `bytemuck` (`1vfg5iv`, `146pabg`, `16h7472`) | `bytemuck`, `from_raw_parts` | `Bytes` with checked LE readers/writers, `String::bytes`/`from_bytes` | 4 |
| 6 | FFI / libc / syscalls (`wor3sc`, `1wdtqzy`) | `unsafe extern "C"` | More `std::` wrappers + `safety` clause + audit; declarative `foreign` later | 8 |
| 7 | mmap / shared memory (`wyq3ih`, `sn4zl4`) | `unsafe { Mmap::map(&f) }` | `std::mmap::open` safe-by-copy; raw zero-copy stays `unsafe` | 8 |
| 8 | `static mut` / lazy globals (`wvhutf`, `1wvxcn`) | `OnceLock`, `lazy_static` | `global val/var` items, deterministic init | 5 |
| 9 | SIMD intrinsics (`190hjmk`, `chph9t`, `p99e80`) | `std::arch`, `fearless_simd` | `F64x4` / `I32x8` portable vector types | 7 |
| 10 | UTF-8 unchecked (`5ttqp6`, `1b2ltb`) | `from_utf8_unchecked` | `String::from_bytes` validates; `String::chars`/`char_slice` | 4 |
| 11 | Async / `Pin` (`e0ue9x`, `1c0onwb`) | manual `Future` + `Pin` | If async lands, box state machines in the compiler; no user `Pin` | future |
| 12 | Conditional-return borrowck / Polonius (`17e8xcj`, `1l8ly03`, `qi3ye9`, `1vwkw7v`) | restructure or `unsafe` | CFG-based liveness in `ownership.rs` | 9 |

The rest of this document is the exact change list.

## Compiler source map

Every change lands in the files below. This table is the index; the phases
give the exact code.

| File | Functions / items touched | New code | Phase |
|---|---|---|---|
| `crates/cremona_core/src/ast.rs` | `Ty`, `ExprKind`, `Program`, `Item`, `ForeignItem`, `InlineForeign` | `GlobalDecl`, `ExprKind::Global`, `UnsafeBlock { safety }`, `safety` fields | 0, 2–7 |
| `crates/cremona_core/src/token.rs` | `Tok` | contextual `global` (no new token) | 5 |
| `crates/cremona_core/src/parser.rs` | `parse_item`, `parse_type_inner`, `parse_unsafe_expr`, `parse_inline_foreign`, `parse_postfix` | `global` item, `safety` clause, `Map`/`Arena`/`Idx`/`Bytes` type names | 0, 2–7 |
| `crates/cremona_core/src/sema.rs` | `resolve_ty`, `is_copy_ty`, `record_ty`, `check_vec_method`, `check_str_method`, `check_map_method`, `check_arena_method`, `check_bytes_method`, `check_simd_method`, `check_call`, `Checked` | builtin types, method signatures, `unsafe_sites`, globals | 0–8 |
| `crates/cremona_core/src/codegen.rs` | `cty`, `ctype_inst`, `LNode`, `layout_order`, `emit_adts`, `emit_*_layout`, `emit_vec_runtime`, `emit_vec_method`, `emit_str_method`, `emit_*_fns`, `emit_expr`, `emit_index_offset`, `emit_block` | layouts, runtime helpers, method lowering, bounds elision, global init | 0–8 |
| `crates/cremona_core/src/ownership.rs` | `number_uses` (→ `build_cfg`), `Loan`, `check_expr`, `walk_expr` | CFG liveness, `Pair`/`BytesView` loans | 9 |
| `crates/cremona_core/src/pipeline.rs` | `check_unit`, `Options` | `--deny-unsafe`, audit walk | 0 |
| `crates/cremona_core/src/audit.rs` | new module | `UnsafeSite`, `walk_program` | 0 |
| `crates/cremona_cli/src/main.rs` | `main`, `cmd_fix`, new `cmd_unsafe_audit` | `unsafe-audit` subcommand | 0 |

### Consolidated AST additions

```rust
// ast.rs — Program gains:
pub globals: Vec<GlobalDecl>,

// ast.rs — Item gains:
Global(GlobalDecl),

// ast.rs — new struct:
pub struct GlobalDecl {
    pub id: NodeId,
    pub name: String,
    pub name_span: Span,
    pub ty: Ty,
    pub init: Expr,
    pub mutable: bool,
    pub is_pub: bool,
    pub module: String,
    pub cfg: Vec<String>,
    pub span: Span,
}

// ast.rs — ExprKind gains:
Global(String),
UnsafeBlock { body: Block, safety: Option<String> },

// ast.rs — ForeignItem / InlineForeign gain:
pub safety: String,
```

### Consolidated `Ty` additions

```rust
// All are `Ty::Generic { base, args }`; bare names resolve to zero-arg form.
("Arena", 1)        // Arena<T>
("Idx", 1)          // Idx<T>
("Pair", 1)         // Pair<T> (phase 1, optional)
("Map", 2)          // Map<K, V>, K ∈ {String, Int64}
("Bytes", 0)        // owned byte buffer
("F64x4", 0)        // SIMD
("I32x8", 0)        // SIMD
```

### Consolidated `is_copy_ty` additions (`sema.rs:129`)

```rust
Ty::Generic { base, .. } if base == "Idx"   => true,
Ty::Generic { base, .. } if base == "Arena" => false,
Ty::Generic { base, .. } if base == "Map"   => false,
Ty::Generic { base, .. } if base == "Bytes" => false,
Ty::Generic { base, .. } if base == "Pair"  => false,
```

### Consolidated codegen dispatch

`ExprKind::Method` (`codegen.rs:7038`) gains, in this order:

```rust
if matches!(&rt, Ty::Generic { base, .. } if base == "Arena") { ... }
if matches!(&rt, Ty::Generic { base, .. } if base == "Idx")   { ... }
if matches!(&rt, Ty::Generic { base, .. } if base == "Map")   { ... }
if matches!(&rt, Ty::Generic { base, .. } if base == "Bytes") { ... }
if matches!(&rt, Ty::Generic { base, .. } if base == "F64x4" || base == "I32x8") { ... }
```

Layout emission is not one function. New container types need **four** edits,
or they silently fall into `LNode::Union` and get a tagged-union layout:

1. `enum LNode` (`codegen.rs:824`) — add `Arena(String)`, `Idx(String)`,
   `Map(String)`, `Pair(String)`, `Bytes(String)`, `Simd(String)`.
2. `layout_order` (`codegen.rs:1805`) — in the `dep_of_ty` closure
   (`1821`) and the `generic_insts` loop (`1864`), map each new `base` to its
   `LNode`, exactly like the existing `Vec`/`Mat`/`StringIndex` arms.
3. `emit_adts` (`codegen.rs:2122`) — add the `LNode::*` match arms that call
   the new `emit_*_layout` functions.
4. Add `emit_arena_layout`, `emit_idx_layout`, `emit_map_layout`,
   `emit_pair_layout`, `emit_bytes_layout`, `emit_simd_layout` beside
   `emit_vec_layout` (`codegen.rs:1995`) and
   `emit_string_index_layout` (`codegen.rs:2024`).

Runtime helpers (`emit_arena_fns`, `emit_map_fns`, …) are called from
`lower_bundle` (`codegen.rs:737`) beside `emit_string_index_fns`
(`codegen.rs:3321`).

---

## Phase 0 — Safety infrastructure (do first, ~1 week)

### 0.1 `safety "..."` clause on every unsafe construct

**Why.** Rust's `unsafe` has no place to state *why* the code is sound.
Cremona can require it.

**AST (`crates/cremona_core/src/ast.rs`).**

```rust
// Replace `UnsafeBlock(Block)` at ast.rs:640.
UnsafeBlock {
    body: Block,
    /// Required `safety "why this is sound"` text. `None` only for the
    /// deprecated bare form (W1007).
    safety: Option<String>,
},
```

```rust
// ForeignItem (ast.rs:89) and InlineForeign (ast.rs:148) gain:
pub safety: String,
```

**Parser (`parser.rs`).**

- `parse_unsafe_expr` (around `parser.rs:3266`): after `unsafe`, accept an
  optional `safety` identifier followed by a string literal; build
  `UnsafeBlock { body, safety: Some(text) }`. Bare `unsafe { ... }` still
  parses with `safety: None` and emits `W1007`.
- `parse_inline_foreign` (`parser.rs:3476`): grammar becomes
  `unsafe rust safety "..." (args) -> T { ... }`; missing clause is `E0011`.
- Top-level `unsafe rust { ... }` (`parser.rs:400`): same requirement.
- `unsafe asm(...)`: add an optional trailing `safety "..."`; missing clause
  is `W1007` (asm is already inherently unsafe, so warn first).

**Sema (`sema.rs`).**

- `ExprKind::UnsafeBlock { body, safety }` joins `ExprKind::Block(body)` in
  every match: `sema.rs:548`, `1713`, `3245`; `codegen.rs:6714`;
  `ownership.rs:254`, `1282`, `2158`.
- `mode exp` denies `W1007` (existing warning policy).

**CLI (`crates/cremona_cli/src/main.rs`).**

Add `cremona unsafe-audit [--json] <entry>`:

```rust
// New subcommand; reuses the normal front end, then walks the AST.
fn cmd_unsafe_audit(path: &Path) -> ExitCode {
    let checked = /* front_end_file(...) */;
    let mut rows = Vec::new();
    walk_program(&checked.program, &mut |site| {
        rows.push(site); // file, line, kind, safety text
    });
    // Exit 1 if any site has an empty/absent safety clause.
}
```

`walk_program` lives in `cremona_core::audit` so the LSP can reuse it.

**Test.** `cremona-tests/compile-fail/unsafe_missing_safety.cremona` →
`E0011`; `cremona-tests/audit/unsafe_sites.cremona` with an expected text
snapshot.

### 0.2 `--deny-unsafe` for application code

**Pipeline (`pipeline.rs`).** Add `pub deny_unsafe: bool` to `Options`; in
`check_unit`, if set and the audit walk finds any site, emit `E0012` at each
span. This gives CI a way to prove an application never touches `unsafe`.

### 0.3 `Checked.unsafe_sites`

Add to `Checked` (`sema.rs:48`):

```rust
pub unsafe_sites: Vec<crate::audit::UnsafeSite>,
```

`audit::UnsafeSite { file: Option<String>, span: Span, kind: UnsafeKind,
safety: Option<String> }`. Filled by a single post-sema walk in `pipeline.rs`
so the CLI and `--deny-unsafe` share one traversal.

---

## Phase 1 — Iteration and disjoint `Vec` access (~2 weeks)

This kills the largest bucket: performance loops and "two mutable elements".

### 1.1 New `Vec` methods

**Sema (`sema.rs::check_vec_method`, starts at 5408).** Add arms next to the
existing `"get"`, `"slice"`, `"sort"` arms:

```rust
"swap" => {
    // `v.swap(i, j)` — bounds-checked, no aliasing.
    self.expect_int_args(args, 2, "swap");
    Ty::Unit
}
"get2" => {
    // `v.get2(i, j) -> Option<Vec<T>>` — two owned copies (read-only).
    self.expect_int_args(args, 2, "get2");
    opt_of(vec_of(elem.clone()))
}
"set2" => {
    // `v.set2(i, j, a, b)` — write two slots atomically w.r.t. bounds.
    self.expect_int_args(args, 2, "set2");
    self.expect_ty_args(&args[2..], elem, "set2");
    Ty::Unit
}
"map2_inplace" => {
    // `v.map2_inplace(i, j, f)` where `f: fun(T, T) -> T` writes to i,
    // `g` writes to j; both bounds-checked, evaluation order fixed.
    // (Named functions only; closures are deferred.)
    self.expect_int_args(args, 2, "map2_inplace");
    let f = self.fun_value_sig(&args[2], "map2_inplace", 2, &[elem.clone(), elem.clone()])?;
    if f.1 != *elem { /* E0201 */ }
    Ty::Unit
}
"extend_from_slice" => {
    self.expect_borrowed_vec(&args[0], elem, "extend_from_slice");
    Ty::Unit
}
"truncate" => { self.expect_int_args(args, 1, "truncate"); Ty::Unit }
"clear" => { self.expect_no_args(args, "clear"); Ty::Unit }
"insert" => {
    self.expect_int_args(args, 1, "insert");
    self.expect_ty_args(&args[1..], elem, "insert");
    Ty::Unit
}
"remove" => { self.expect_int_args(args, 1, "remove"); elem.clone() }
"swap_remove" => { self.expect_int_args(args, 1, "swap_remove"); elem.clone() }
"retain" => {
    let f = self.fun_value_sig(&args[0], "retain", 1, &[elem.clone()])?;
    if f.1 != Ty::Bool { /* E0201 */ }
    Ty::Unit
}
"binary_search" => {
    self.expect_ty_args(args, elem, "binary_search");
    opt_of(Ty::Int64)
}
"chunks" => {
    self.expect_int_args(args, 1, "chunks");
    vec_of(vec_of(elem.clone()))
}
"windows" => {
    self.expect_int_args(args, 1, "windows");
    vec_of(vec_of(elem.clone()))
}
"indices" => { self.expect_no_args(args, "indices"); vec_of(Ty::Int64) }
```

Helpers to add beside `check_vec_method`:

```rust
fn expect_int_args(&mut self, args: &[Expr], n: usize, what: &str) { ... }
fn expect_no_args(&mut self, args: &[Expr], what: &str) { ... }
fn expect_ty_args(&mut self, args: &[Expr], want: &Ty, what: &str) { ... }
fn expect_borrowed_vec(&mut self, arg: &Expr, elem: &Ty, what: &str) { ... }
```

`extend_from_slice` takes `&Vec<T>`: `sema.rs::check_call_resolved` already
handles `&` parameters (`sema.rs:8250`), so the signature is
`fn(&Vec<T>)` and the call site is `v.extend_from_slice(&other)`.

### 1.2 Runtime (`codegen.rs::emit_vec_method`, starts at 3950)

Add arms; each lowers to a new `vvec_<T>_*` helper emitted by
`emit_vec_runtime` (`codegen.rs:2890`):

```rust
"swap" => Ok(format!("vvec_{}_swap({}, (int64_t)({}), (int64_t)({}))",
                     iname, rptr, a, b)),
"get2" => Ok(format!("vvec_{}_get2({}, (int64_t)({}), (int64_t)({}))",
                     iname, rptr, a, b)),
"set2" => Ok(format!("vvec_{}_set2({}, (int64_t)({}), (int64_t)({}), {}, {})",
                     iname, rptr, a, b, va, vb)),
"extend_from_slice" => Ok(format!("vvec_{}_extend({}, &{})", iname, rptr, other)),
"truncate" => Ok(format!("vvec_{}_truncate({}, (int64_t)({}))", iname, rptr, n)),
"clear" => Ok(format!("vvec_{}_clear({})", iname, rptr)),
"insert" => Ok(format!("vvec_{}_insert({}, (int64_t)({}), {})", iname, rptr, i, x)),
"remove" => Ok(format!("vvec_{}_remove({}, (int64_t)({}))", iname, rptr, i)),
"swap_remove" => Ok(format!("vvec_{}_swap_remove({}, (int64_t)({}))", iname, rptr, i)),
"retain" => Ok(format!("vvec_{}_retain({}, {})", iname, rptr, f)),
"binary_search" => Ok(format!("vvec_{}_bsearch({}, {})", iname, rptr, x)),
"chunks" => Ok(format!("vvec_{}_chunks({}, (int64_t)({}))", iname, rptr, n)),
"windows" => Ok(format!("vvec_{}_windows({}, (int64_t)({}))", iname, rptr, n)),
"indices" => Ok(format!("vvec_{}_indices({})", iname, rptr)),
```

C templates (inside the existing `format!` block in `emit_vec_runtime`,
`codegen.rs:2918`):

```c
static void vvec_@I@_swap(@CT@ *v, int64_t i, int64_t j) {
    if (i < 0 || i >= v->len || j < 0 || j >= v->len) {
        fprintf(stderr, "index out of bounds\n"); abort();
    }
    @ET@ t = v->data[i]; v->data[i] = v->data[j]; v->data[j] = t;
}
static @OPT@ vvec_@I@_get2(@CT@ *v, int64_t i, int64_t j) {
    if (i < 0 || i >= v->len || j < 0 || j >= v->len) {
        return (@OPT@){ .tag = 1 };
    }
    @CT@ out = vvec_@I@_with_capacity(2);
    vvec_@I@_push(&out, CLONE(v->data[i]));
    vvec_@I@_push(&out, CLONE(v->data[j]));
    return (@OPT@){ .tag = 0, .u.some = out };
}
static void vvec_@I@_set2(@CT@ *v, int64_t i, int64_t j,
                          @ET@ a, @ET@ b) {
    if (i < 0 || i >= v->len || j < 0 || j >= v->len) {
        fprintf(stderr, "index out of bounds\n"); abort();
    }
    DESTROY(v->data[i]); v->data[i] = a;
    DESTROY(v->data[j]); v->data[j] = b;
}
static void vvec_@I@_extend(@CT@ *v, @CT@ *src) {
    vvec_@I@_reserve(v, src->len);
    for (int64_t i = 0; i < src->len; ++i) {
        vvec_@I@_push(v, CLONE(src->data[i]));
    }
}
static void vvec_@I@_truncate(@CT@ *v, int64_t n) {
    if (n < 0) { fprintf(stderr, "index out of bounds\n"); abort(); }
    if (n >= v->len) return;
    for (int64_t i = n; i < v->len; ++i) DESTROY(v->data[i]);
    v->len = n;
}
static void vvec_@I@_clear(@CT@ *v) { vvec_@I@_truncate(v, 0); }
static void vvec_@I@_insert(@CT@ *v, int64_t i, @ET@ x) {
    if (i < 0 || i > v->len) {
        fprintf(stderr, "index out of bounds\n"); abort();
    }
    vvec_@I@_reserve(v, 1);
    memmove(&v->data[i + 1], &v->data[i],
            (size_t)(v->len - i) * sizeof(@ET@));
    v->data[i] = x; v->len++;
}
static @ET@ vvec_@I@_remove(@CT@ *v, int64_t i) {
    if (i < 0 || i >= v->len) {
        fprintf(stderr, "index out of bounds\n"); abort();
    }
    @ET@ out = v->data[i];
    memmove(&v->data[i], &v->data[i + 1],
            (size_t)(v->len - i - 1) * sizeof(@ET@));
    v->len--;
    return out;
}
static @ET@ vvec_@I@_swap_remove(@CT@ *v, int64_t i) {
    if (i < 0 || i >= v->len) {
        fprintf(stderr, "index out of bounds\n"); abort();
    }
    @ET@ out = v->data[i];
    v->data[i] = v->data[v->len - 1];
    v->len--;
    return out;
}
static @VCT@ vvec_@I@_indices(@CT@ *v) {
    @VCT@ out = vvec_Vec_Int64_with_capacity(v->len);
    for (int64_t i = 0; i < v->len; ++i) vvec_Vec_Int64_push(&out, i);
    return out;
}
```

`chunks` / `windows` return `Vec<Vec<T>>`; emit them in
`emit_vec_runtime` only when `Vec<Vec<T>>` is in `generic_insts` (the
existing instantiation walk already handles nested `Vec`).

`retain` / `binary_search` take a named function pointer, exactly like the
existing `map`/`filter` kernels (`emit_fun_kernel`, `codegen.rs:4254`).

### 1.3 `Pair<T>` (optional, zero-copy follow-up)

If copies are too slow for a hot path, add a builtin borrow type:

```rust
// ast.rs Ty
Ty::Generic { base: "Pair", args: vec![T] }
```

```c
typedef struct { @CT@ *v; int64_t i, j; } VPair_@I@;
```

`Vec::pair(i, j) -> Option<Pair<T>>` returns a header pointing at the `Vec`
(not at `data`, so a realloc is observed). Methods: `get0`, `get1`, `set0`,
`set1`, `swap`. The ownership checker treats a `Pair` binding as a shared
loan on the receiver (see 9.3), so the vector cannot be moved or resized while
the pair is live. This is the only new borrow-tracked value type; everything
else is copy-based.

**Tests.**

- `cremona-tests/compile-pass/vec_disjoint.cremona`: `v.swap`, `v.set2`,
  `v.get2`, `v.insert`, `v.remove`, `v.extend_from_slice`.
- `cremona-tests/compile-fail/vec_swap_oob.cremona`: runtime trap is tested
  by the `run-fail` suite, not compile-fail.
- `cremona-tests/run/vec_pair.cremona`: two-element algorithm matches a
  reference implementation.

---

## Phase 2 — `Arena<T>` + `Idx<T>` (~3 weeks)

This removes the self-referential-struct / linked-list / graph bucket.

### 2.1 Types

**Sema (`sema.rs::resolve_ty`, 1277).** Extend the builtin match:

```rust
("Arena", 1) | ("Idx", 1) | ("Pair", 1) | ("Map", 2) => { ... }
```

Bare `Bytes`, `F64x4`, `I32x8` resolve in the `Ty::Named` arm.

**`is_copy_ty` (`sema.rs:129`).**

```rust
Ty::Generic { base, .. } if base == "Idx" => true,   // slot + generation
Ty::Generic { base, .. } if base == "Arena" => false,
Ty::Generic { base, .. } if base == "Map" => false,
Ty::Generic { base, .. } if base == "Bytes" => false,
Ty::Generic { base, .. } if base == "Pair" => false,
```

**`record_ty` (`sema.rs:1186`).** Add `Arena`, `Idx`, `Map`, `Pair` to the
recursive-instantiation list so nested element layouts are emitted.

### 2.2 Layout and runtime (`codegen.rs`)

Add to `emit_generic_layouts` (the `match` at `codegen.rs:2024`):

```c
// Arena<T>: data + generation + liveness, so a freed slot cannot be reused
// by a stale Idx.
typedef struct {
    @ET@ *data;
    uint32_t *gen;
    uint8_t *live;
    int64_t len, cap;
} VArena_@I@;

typedef struct { int64_t slot; uint32_t gen; } VIdx_@I@;
```

Emit helpers next to `emit_string_index_fns` (`codegen.rs:3321`):

```c
static VArena_@I@ va_@I@_new(void) { ... }
static VIdx_@I@ va_@I@_alloc(VArena_@I@ *a, @ET@ x) {
    // Reuse a free slot if one exists, else grow. Bump generation on reuse.
}
static @OPT@ va_@I@_get(VArena_@I@ *a, VIdx_@I@ i) {
    if (i.slot < 0 || i.slot >= a->len) return (@OPT@){ .tag = 1 };
    if (!a->live[i.slot] || a->gen[i.slot] != i.gen) return (@OPT@){ .tag = 1 };
    return (@OPT@){ .tag = 0, .u.some = CLONE(a->data[i.slot]) };
}
static int va_@I@_set(VArena_@I@ *a, VIdx_@I@ i, @ET@ x) {
    if (!va_@I@_valid(a, i)) return 0;
    DESTROY(a->data[i.slot]); a->data[i.slot] = x; return 1;
}
static int va_@I@_free(VArena_@I@ *a, VIdx_@I@ i) {
    if (!va_@I@_valid(a, i)) return 0;
    DESTROY(a->data[i.slot]); a->live[i.slot] = 0; a->gen[i.slot]++; return 1;
}
static int va_@I@_valid(VArena_@I@ *a, VIdx_@I@ i) { ... }
```

Drop/clone helpers follow the existing `type_needs_drop` pattern
(`codegen.rs:4720`).

### 2.3 Methods

**Sema (`sema.rs`).** New `check_arena_method` and `check_idx_method`,
dispatched from `ExprKind::Method` (`sema.rs:3728`) before the `Vec` arm:

```rust
Ty::Generic { base, args } if base == "Arena" && args.len() == 1 => { ... }
Ty::Generic { base, args } if base == "Idx" && args.len() == 1 => { ... }
```

`Arena`: `alloc`, `get`, `set`, `update`, `free`, `len`, `clear`, `iter`.
`Idx`: `is_valid`, `slot`, `generation`.

`update(idx, f)` uses `fun_value_sig` (`sema.rs:6306`) with `f: fun(T) -> T`.

**Codegen (`codegen.rs`).** New `emit_arena_method` / `emit_idx_method`,
dispatched from `ExprKind::Method` (`codegen.rs:7038`) before the `Vec` arm.

### 2.4 Stdlib

`stdlib/graph.cremona`:

```cremona
module std.graph;

pub struct Graph {
    // adjacency as arena of neighbor lists; node handle is Idx<Vec<Int64>>
    adj: Arena<Vec<Int64>>,
}

pub fun graph_new(): Graph { ... }
pub fun add_node(g: &mut Graph) -> Idx<Vec<Int64>> { ... }
pub fun add_edge(g: &mut Graph, a: Idx<Vec<Int64>>, b: Idx<Vec<Int64>>) { ... }
pub fun neighbors(g: &Graph, a: Idx<Vec<Int64>>) -> Vec<Int64> { ... }
```

Because `Idx` is a value and `Arena::get` returns a copy, there is no
`&mut` aliasing and no `Rc<RefCell>`.

**Tests.**

- `cremona-tests/compile-pass/arena_graph.cremona`.
- `cremona-tests/run/arena_generation.cremona`: free a slot, reuse it, stale
  `Idx` returns `None`.
- `cremona-tests/compile-pass/arena_selfref.cremona`: a tree with parent and
  child `Idx` fields compiles and runs.

---

## Phase 3 — `Map<K, V>` (~3 weeks)

Generalize `StringIndex` (`codegen.rs:3321`) into a real map. This finishes
the get-or-create story.

### 3.1 Type and restrictions

```rust
Ty::Generic { base: "Map", args: vec![k, v] }
```

`resolve_ty` accepts `("Map", 2)` and rejects `K` other than `String` or
`Int64` with `E0201` ("`Map` keys must be String or Int64; use an `Idx` for
structural keys").

`is_copy_ty`: `Map` is never Copy.

### 3.2 Layout

```c
typedef struct {
    @KT@ *keys;
    @VT@ *vals;
    uint64_t *hashes;
    uint8_t *live;
    int64_t len, cap;
    int64_t *buckets;
    int64_t bucket_cap;
} VMap_@K@_@V@;
```

`@KT@` is `VStr` or `int64_t`; hashing is `v_hash_str` or identity. The
existing open-addressed table in `vsi_*` is copied verbatim, with `keys` /
`vals` arrays added.

### 3.3 Methods

**Sema (`sema.rs`).** New `check_map_method`, dispatched before `Vec`:

```rust
"len" => Ty::Int64,
"contains" => { self.expect_key(args, k); Ty::Bool }
"get" => { self.expect_key(args, k); opt_of(v.clone()) }
"get_or_insert" => {
    // `m.get_or_insert(key, default) -> V`
    // Returns a copy; no `&mut V` escapes, so no borrow conflict.
    self.expect_key(args, k);
    self.expect_ty_args(&args[1..], v, "get_or_insert");
    v.clone()
}
"insert" => {
    // `m.insert(key, value) -> Option<V>` (old value)
    self.expect_key(args, k);
    self.expect_ty_args(&args[1..], v, "insert");
    opt_of(v.clone())
}
"remove" => { self.expect_key(args, k); opt_of(v.clone()) }
"update" => {
    // `m.update(key, f) -> Bool`; `f: fun(V) -> V`
    self.expect_key(args, k);
    let f = self.fun_value_sig(&args[1], "update", 1, &[v.clone()])?;
    if f.1 != *v { /* E0201 */ }
    Ty::Bool
}
"keys" => vec_of(k.clone()),
"values" => vec_of(v.clone()),
"clear" => Ty::Unit,
```

For non-Copy `V`, `get` / `get_or_insert` / `insert` clone. Document it, and
add `take(key) -> Option<V>` (moves out) for the non-Copy fast path.

### 3.4 Codegen

`emit_map_fns` mirrors `emit_string_index_fns` (`codegen.rs:3321`). Add
`emit_map_method` next to `emit_string_index_method` (`codegen.rs:4203`).

`StringIndex` becomes a deprecated alias:

```rust
// sema.rs resolve_ty
"StringIndex" => Ty::Generic { base: "Map", args: vec![Ty::Str, Ty::Int64] }
```

Keep the old C symbol names for one release (W1008 deprecation), then delete.

**Tests.**

- `cremona-tests/run/map_get_or_insert.cremona`: counts words, compares with
  `StringIndex`.
- `cremona-tests/run/map_int_keys.cremona`.
- `cremona-tests/compile-pass/map_update.cremona`.

---

## Phase 4 — `Bytes` and checked byte views (~2 weeks)

This replaces `transmute` / `bytemuck` for parsers.

### 4.1 Type

```rust
Ty::Named("Bytes") -> Ty::Generic { base: "Bytes", args: vec![] }
```

```c
typedef struct { unsigned char *data; int64_t len; } VBytes;
```

`Bytes` **owns** its buffer (copy semantics). This avoids lifetime tracking
entirely; a zero-copy `BytesView` can be added later with a loan.

### 4.2 Constructors and methods

**Sema (`sema.rs::check_str_method`, 6918).**

```rust
"bytes" => { self.expect_no_args(args, "bytes"); bytes_ty() }   // copies
"from_bytes" => { /* static: String::from_bytes(&Bytes) -> Result<String,String> */ }
"chars" => { self.expect_no_args(args, "chars"); vec_of(Ty::Int64) }
"char_len" => { self.expect_no_args(args, "char_len"); Ty::Int64 }
"char_slice" => { self.expect_int_args(args, 2, "char_slice"); Ty::Str }
```

**`Bytes` methods (`sema.rs`, new `check_bytes_method`).**

```rust
"len" => Ty::Int64,
"get" => { self.expect_int_args(args, 1, "get"); opt_of(Ty::Int64) }
"u8" | "u16_le" | "u32_le" | "u64_le" | "i32_le" | "i64_le"
    => { self.expect_int_args(args, 1, ...); opt_of(Ty::Int64) }
"f32_le" | "f64_le" => { self.expect_int_args(args, 1, ...); opt_of(Ty::Float64) }
"slice" => { self.expect_int_args(args, 2, "slice"); bytes_ty() }
"to_string" => { self.expect_no_args(args, "to_string"); res_of(Ty::Str, Ty::Str) }
"write_u8" | "write_u16_le" | "write_u32_le" | "write_u64_le"
    => { self.expect_int_args(args, 2, ...); Ty::Bool }
```

**Codegen.** `emit_bytes_method` + runtime helpers:

```c
static int64_t vb_u32_le(VBytes b, int64_t at) {
    if (at < 0 || at + 4 > b.len) return -1; // caller checks via Option
    return (int64_t)b.data[at]
         | ((int64_t)b.data[at+1] << 8)
         | ((int64_t)b.data[at+2] << 16)
         | ((int64_t)b.data[at+3] << 24);
}
static VBytes vb_slice(VBytes b, int64_t lo, int64_t hi) { ... }
static int vb_utf8_valid(VBytes b) { /* DFA / manual decoder */ }
```

`String::bytes()` copies `s->s[0..len]` into a fresh `VBytes`.
`String::from_bytes(&Bytes)` validates UTF-8 and returns
`Result<String, String>`; never constructs an invalid `String`.

### 4.3 Numeric vector views

Add `Vec<Int32|Int64|Float64>::to_bytes_le() -> Bytes` and
`Vec<...>::from_bytes_le(&Bytes) -> Result<Vec<...>, String>`. Sema gates on
the element type; codegen emits a per-element-type loop (no `memcpy` cast,
so endianness and alignment are explicit). This is the safe replacement for
`bytemuck::cast_slice`.

**Tests.**

- `cremona-tests/run/bytes_roundtrip.cremona`: write then read LE values.
- `cremona-tests/run/bytes_utf8.cremona`: invalid UTF-8 returns `Err`.
- `cremona-tests/run/bytes_vs_stdlib.cremona`: `std::bytes` and `Bytes`
  agree on a corpus.

---

## Phase 5 — Safe globals (~1 week)

### 5.1 Syntax

```cremona
global val TAU: Float64 = 6.283185307179586;
global var counter: Int64 = 0;
```

**Lexer/token (`token.rs`).** `global` stays a contextual identifier; add
`looks_like_global()` in `parser.rs` (peek `Ident`, then `Val`/`Var`/`Mut`,
then `Ident`, then `:`). This avoids breaking `global` as a variable name.

**AST (`ast.rs`).**

```rust
pub struct GlobalDecl {
    pub id: NodeId,
    pub name: String,
    pub name_span: Span,
    pub ty: Ty,
    pub init: Expr,
    pub mutable: bool,
    pub is_pub: bool,
    pub module: String,
    pub cfg: Vec<String>,
    pub span: Span,
}
```

Add `pub globals: Vec<GlobalDecl>` to `Program` (`ast.rs:6`) and
`Item::Global(GlobalDecl)` (`ast.rs:78`).

`ExprKind::Global(String)` (`ast.rs:525`) for reads. `Assign` to a global
uses `Place::Var(name)` and sema checks `mutable`.

### 5.2 Sema

- Resolve `ty`, check `init` against it, record `Checked.globals:
  HashMap<String, GlobalDecl>`.
- Resolve `ExprKind::Global(name)` to the declared type; `E0401` if unknown.
- Reject assignment to `global val` with `E0205`.
- Reject `par_sum` / `par_map` in a function that reads or writes a
  `global var` (single-threaded contract); `E0201` with help "pass state as a
  parameter".

### 5.3 Codegen

Emit in declaration order:

```c
static @T@ g_@NAME@;           // zero-initialized
static void cremona_init_globals(void) {
    g_TAU = 6.283185307179586;
    g_counter = 0;
}
```

Call `cremona_init_globals();` as the first statement of `main`
(`codegen.rs:4970` and the script-mode `main` at `codegen.rs:5026`). Reads
lower to `g_@NAME@`; writes lower to the same lvalue.

**Tests.**

- `cremona-tests/compile-pass/global_val.cremona`.
- `cremona-tests/compile-fail/global_val_assign.cremona` (`E0205`).
- `cremona-tests/compile-fail/global_par_race.cremona` (`E0201`).

---

## Phase 6 — Bounds-check elision in canonical loops (~1 week)

Safe by construction already; this removes the *performance* reason to reach
for `get_unchecked`.

**Codegen (`codegen.rs`).**

Add a proof stack:

```rust
struct BoundsProof {
    var: String,        // loop variable, e.g. `i`
    base: NodeId,       // `v` in `for i in 0..v.len()`
    len_tmp: String,    // hoisted `hi` temp (already exists at 5579)
    body: *const Block, // for the mutation scan
}
```

In `Stmt::For` / `ForIter::Range` (`codegen.rs:5560`), detect:

```rust
// hi is `receiver.len()` and receiver is a plain `Var`
if let ExprKind::Method { receiver, method, .. } = &hi.kind {
    if method == "len" {
        if let ExprKind::Var(name) = &receiver.kind {
            if !block_mutates_var(body, name) {
                self.bounds_proofs.push(BoundsProof { ... });
            }
        }
    }
}
```

`block_mutates_var` is a new AST walk: `true` for any `Assign` whose target
roots at `name`, and for mutating methods (`push`, `pop`, `resize`, `insert`,
`remove`, `swap`, `set2`, `clear`, `truncate`, `sort`, `fill`, `copy_from`,
`extend_from_slice`). Borrows (`&v`) are fine.

In `emit_index_offset` (`codegen.rs:946`), before emitting the bounds check:

```rust
if let Some(p) = self.bounds_proofs.iter().rev().find(|p| {
    p.base == base_id && index_is_var(&indices[0], &p.var)
}) {
    // `0 <= i < v.len()` is already the loop guard.
    return Ok(i.clone());
}
```

This is a pure optimization: if the proof is wrong, the emitted code is still
safe because the loop guard enforces the bound. The proof only removes a
redundant check, never adds trust.

**Tests.** `cremona-tests/perf/bounds_elision.cremona` checks the generated C
with a `// CHECK-NOT: index out of bounds` style fixture (the harness already
supports `build` output snapshots).

---

## Phase 7 — Safe SIMD types (~3 weeks)

### 7.1 Types

```rust
Ty::Named("F64x4") -> Ty::Generic { base: "F64x4", args: vec![] }
Ty::Named("I32x8") -> Ty::Generic { base: "I32x8", args: vec![] }
```

```c
typedef struct { double v[4]; } VF64x4;
typedef struct { int32_t v[8]; } VI32x8;
```

These are plain value structs; GCC/Clang auto-vectorize the elementwise loops.
No intrinsics, no `unsafe`.

### 7.2 Operations

**Sema.** `check_simd_method` for `F64x4`:

```rust
"splat" => { self.expect_ty_args(args, &Ty::Float64, "splat"); simd_ty("F64x4") }
"load" => {
    // `x.load(&v, at) -> Option<F64x4>`; bounds-checked.
    self.expect_borrowed_vec(&args[0], &Ty::Float64, "load");
    self.expect_int_args(&args[1..], 1, "load");
    opt_of(simd_ty("F64x4"))
}
"store" => {
    // `x.store(&mut v, at) -> Bool`; bounds-checked.
    self.expect_borrowed_vec_mut(&args[0], &Ty::Float64, "store");
    self.expect_int_args(&args[1..], 1, "store");
    Ty::Bool
}
"sum" | "min" | "max" => Ty::Float64,
```

`+`, `-`, `*`, `/` on `F64x4` are added in `sema.rs::check_binop` (find the
`BinOp` type table) and lowered in `codegen.rs` to elementwise loops.

### 7.3 Runtime

```c
static VF64x4 vf64x4_add(VF64x4 a, VF64x4 b) {
    VF64x4 r; for (int i = 0; i < 4; ++i) r.v[i] = a.v[i] + b.v[i]; return r;
}
static VF64x4 vf64x4_load(VVec_Float64 *v, int64_t at) { ... }
static int vf64x4_store(VVec_Float64 *v, int64_t at, VF64x4 x) { ... }
```

**Tests.** `cremona-tests/run/simd_axpy.cremona` matches a scalar loop
bit-for-bit (same operation order).

---

## Phase 8 — Shrink the FFI seam (~ongoing)

FFI, mmap, and asm cannot be eliminated. The goal is to make application code
never write them.

### 8.1 More audited `std::` wrappers

Add to `stdlib/` (each contains `unsafe rust safety "..."` internally):

- `stdlib/os.cremona`: `os_name`, `os_arch`, `cpu_count`, `home_dir`,
  `temp_dir`.
- `stdlib/time.cremona`: `now_unix`, `monotonic_ns`, `sleep_ms`.
- `stdlib/mmap.cremona`: `MappedFile` safe-by-copy:

```cremona
pub struct MappedFile { data: String, }

pub fun mmap_open(path: &String) -> Result<MappedFile, String> {
    // `read_file` already copies; no unsafe in the public surface.
}
pub fun mmap_slice(f: &MappedFile, lo: Int64, hi: Int64) -> Option<String> { ... }
```

Raw zero-copy `MappedFile::view` stays behind `unsafe rust` and is documented
as "another process may mutate this".

### 8.2 Declarative `foreign` block (later)

If application code still needs a C symbol, add:

```cremona
foreign "C" {
    fun getpid() -> Int32;
    fun strlen(s: &String) -> Int64;
}
```

AST: `ForeignDecl { abi, name, params, ret, symbol, safety, module, cfg }`.
Parser: new item in `parse_item` (`parser.rs:390`). Sema: type-check calls
against `Checked.foreign_decls`. Codegen: emit `extern` prototypes. This is a
larger change; the audited stdlib wrappers cover most needs first.

---

## Phase 9 — Borrow checker improvements (~4 weeks)

### 9.1 CFG-based liveness (Polonius-style)

Current `ownership.rs::number_uses` (line 76) numbers statements linearly and
uses one `last_use` per variable. That is conservative across branches and
loops, which is exactly the "returning a value messes with borrows" complaint.

Replace with:

```rust
struct Cfg {
    blocks: Vec<BasicBlock>,          // stmts + terminator
    preds: Vec<Vec<usize>>,
    succs: Vec<Vec<usize>>,
}
struct BasicBlock { stmts: Vec<usize>, term: Term }
```

- Build the CFG in `number_uses` (rename to `build_cfg`).
- Compute `live_in` / `live_out` per block with backward dataflow
  (`gen`/`kill` over loan sets).
- `Loan` end becomes `live_out: HashSet<usize>` instead of `end: usize`.
- `check_expr` consults `loan_live_at(cur)`.

This is a drop-in replacement for the `Loan` bookkeeping; the rest of the
checker (places, overlap, move state) is unchanged.

### 9.2 Better diagnostics

When `E0201` / `E0302` fires on a `Vec` index pair, suggest the new API:

```text
help: use `v.swap(i, j)` or `v.set2(i, j, a, b)` instead of two mutable
      borrows; see `cremona explain E0302`
```

Add `cremona explain <code>` if not already present.

### 9.3 `Pair` / `BytesView` loan tracking

If the zero-copy variants ship, add a `LoanKind::View` to `ownership.rs`:
`let p = v.pair(i, j)` creates a shared loan on `v` held by `p`; moving or
resizing `v` while `p` is live is `E0302`. This is the same machinery as
`&v`, so it is a small extension once the CFG liveness lands.

---

## Test plan

| Area | Fixture | Asserts |
|---|---|---|
| `Vec` disjoint | `compile-pass/vec_disjoint.cremona` | `swap`/`set2`/`get2` type-check and run |
| `Vec` iteration | `compile-pass/vec_iteration.cremona` | `chunks`/`windows`/`indices` |
| Arena | `run/arena_generation.cremona` | stale `Idx` returns `None` |
| Arena | `compile-pass/arena_selfref.cremona` | tree with `Idx` fields |
| Map | `run/map_get_or_insert.cremona` | matches `StringIndex` |
| Bytes | `run/bytes_roundtrip.cremona` | LE write/read round-trips |
| Bytes | `run/bytes_utf8.cremona` | invalid UTF-8 → `Err` |
| Globals | `compile-fail/global_val_assign.cremona` | `E0205` |
| Globals | `compile-fail/global_par_race.cremona` | `E0201` |
| Unsafe | `compile-fail/unsafe_missing_safety.cremona` | `E0011` |
| Unsafe | `audit/unsafe_sites.cremona` | audit snapshot |
| Bounds | `perf/bounds_elision.cremona` | generated C omits check |
| SIMD | `run/simd_axpy.cremona` | matches scalar loop |
| Borrowck | `compile-pass/borrow_return.cremona` | Polonius accepts |

Run `cargo test --workspace` plus the fixture suite
(`cremona-tests/run_fixtures.sh` or the harness used by CI). Note the
pre-existing `inline_foreign::unsafe_block_and_inline_asm_check_and_codegen`
failure; this plan touches that area, so fix it in Phase 0.

---

## Milestones

| Milestone | Phases | Exit criterion |
|---|---|---|
| M1 — Audit | 0 | Every `unsafe` site has a `safety` clause; `--deny-unsafe` works |
| M2 — Data structures | 1, 2 | Graph/tree code has no `unsafe`; `Vec` pair APIs ship |
| M3 — Maps & bytes | 3, 4 | Parsers use `Bytes`; get-or-create uses `Map` |
| M4 — State & speed | 5, 6 | No `static mut`; canonical loops elide checks |
| M5 — SIMD & FFI | 7, 8 | `F64x4` axpy; stdlib wrappers cover OS/time/mmap |
| M6 — Borrowck | 9 | CFG liveness; `Pair`/`BytesView` loans |

## What remains inherently `unsafe`

These are outside the language's memory model. The correct goal is a small,
audited seam, not zero `unsafe`:

- Calling C libraries, syscalls, `dlopen`, platform APIs.
- MMIO, DMA, device registers, shared memory mutated by another process.
- Inline assembly and CPU-specific intrinsics not covered by `F64x4`/`I32x8`.
- Custom allocators and raw allocation internals.
- Data races / atomics with external agents (Cremona has no shared-memory
  threading; `par_*` is deterministic and internal).

## Risks and open questions

1. **Copies vs zero-copy.** `Vec::get2`, `Map::get`, and `Bytes` copy. For
   large elements this is measurable. The `Pair<T>` / `BytesView` follow-ups
   need the Phase 9 loan machinery; do not ship them before it.
2. **`Map<K,V>` codegen size.** Each `(K,V)` instantiation emits a full
   hash table. Cap instantiations per crate (e.g. 64) and emit a diagnostic
   beyond that, mirroring the existing `generic_insts` limits.
3. **`global var` and `par_*`.** The single-threaded contract is a semantic
   restriction, not a runtime check. Document it and enforce it in sema.
4. **SIMD portability.** Plain structs rely on auto-vectorization; on targets
   without it the code is correct but slow. That is acceptable: correctness
   first, and `unsafe asm` remains for hand-tuned kernels.
5. **`unsafe` clause churn.** Requiring `safety` breaks existing code. Ship it
   as `W1007` for one minor release, then `E0011`, exactly like the numeric
   suffix deprecation (`PLAN-DEPRECATE-NUMERIC-SUFFIX.md`).
