# Cremona

<p align="center">
  <img src="docs/logo.png" width="250" alt="Cremona logo">
</p>

Cremona is a small, safe, compiled language for data work. It compiles to
native binaries through C11, with no garbage collector and no runtime:
owned values live in exactly one slot and are freed deterministically at
scope exit. It is for expressing numeric analyses, statistics,
iteration-heavy models, small simulations, directly and fast.

If your analyses currently live in an interpreted statistics environment,
Cremona is the compiled counterpart: the same small scripts for means,
models, and simulations, but checked before they run, freed
deterministically while they run, and shipped as dependency-free binaries.
The 0.3.0 modeling layer (formulas, `lm`/GLM, ANOVA, diagnostics,
contrasts, SQL over frames, validation contracts, causal and meta-analysis
helpers) closes the remaining gap between prototyping and production. The
0.5.0 typed-frame layer adds explicit missing values, multi-key grouping,
typed joins and windows, narrow Parquet/Arrow I/O, and flat lazy plans
alongside the existing `DynamicFrame` paths.

```cremona
func mean(v: Vec<Float64>) -> Float64 {
    var total: Write<Float64> = 0.0
    for x in v {
        total += x
    }
    total / (v.len() as Float64)
}

println(mean(vec![2.0, 4.0, 6.0, 8.0]))  // 5
```

Vectors, loops, functions, floats, with borrow-checked memory safety.
The same core has reproduced textbook results end to end: ordinary least
squares (16/16 statistics match a reference implementation), logistic
regression on the Challenger O-ring data, PageRank power iteration, and
perceptron training, all identical to their references and ASan-clean.

## Quick start

Prerequisites: stable Rust and a C compiler (GCC 16 works out of the box;
`CREMONA_CC` overrides detection).

```sh
cargo build --workspace          # debug compiler at target/debug/cremona
cremona run examples/hello.cremona
# hello, cremona
```

`examples/hello.cremona`:

```cremona
println("hello, cremona")
```

## Tutorial: Swift-Inspired Cremona (`0.8.0`)

Cremona `0.8.0` uses a readable, descriptive syntax that avoids symbolic pointer/reference noise (`cremona fmt` automatically formats legacy `*` / `&` syntax into descriptive form).

### 1. Variables & Permissions (`var`, `Read<T>`, `Write<T>`)

All bindings use `var`, governed by compile-time `Read<T>` (immutable, default) and `Write<T>` (mutable) permissions with zero runtime overhead:

- **`mode imp` (default):** Infers types and defaults to `Read<T>`. Mutation requires `Write<T>`:

  ```cremona
  mode imp;
  var name = "Kenneth"          // inferred Read<String>
  var age: Write<Int32> = 20    // explicit Write<Int32>
  age = age + 1
  ```

- **`mode exp`:** Requires explicit types and `Read<T>` / `Write<T>` permissions on `var` declarations, `global var` items, and non-reference function parameters:

  ```cremona
  mode exp;
  func main() {
      var name: Read<String> = "Kenneth"
      var age: Write<Int32> = 20
      age = age + 1
      println(name, age)
  }
  ```

### 2. Functions, Control Flow & Early Exit (`func`, `guard`, `switch`)

```cremona
func classify(score: Read<Int32>) -> String {
    guard score >= 0 and score <= 100 else {
        return "invalid"
    }
    switch score {
        case 100:
            "perfect"
        case s where s >= 90 and not (s == 100):
            "excellent"
        default:
            "passing"
    }
}

func sum_range() -> Int32 {
    var total: Write<Int32> = 0
    for i in 0..<5 { total += i }   // 0, 1, 2, 3, 4
    for j in 1...3 { total += j }   // 1, 2, 3
    return total
}
```

### 3. Safe References & Raw Pointers (No `*` or `&` Required)

Safe references (`Reference<T>`, `MutableReference<T>`) are borrow-checked and distinct from raw pointers (`Pointer<T>`):

```cremona
func increment(target: MutableReference<Int32>) {
    target.value = target.value + 1
}

func main() {
    var x: Write<Int32> = 10

    // Safe immutable borrow
    var r: Reference<Int32> = borrow(x)
    println(r.value)

    // Safe mutable borrow
    var m: MutableReference<Int32> = borrow_mut(x)
    increment(m)

    // Raw pointer (distinct from safe references)
    var p: Pointer<Int32> = address(of: x)
    var current = p.value
    p.value = current + 9
    println(x)  // 20
}
```

*(C/Rust-style `*T`, `&T`, `&mut T`, `&x`, `&mut x`, and `*p` remain supported as optional shorthands.)*

See [docs/MIGRATION-0.8.0.md](docs/MIGRATION-0.8.0.md) and [docs/SYNTAX-SWIFT.md](docs/SYNTAX-SWIFT.md).

## Language tour

Script mode: the entry file runs top-level statements directly (imp is the
default; `mode imp;` states it explicitly, `mode exp;` opts into strict
explicit mode). A shebang line works for direct execution:

### Variables and Permissions (`var`, `Read<T>`, `Write<T>`)

Cremona 0.8.0 unifies variable declarations under `var` with compile-time
permission qualifiers (`Read<T>` and `Write<T>` — zero runtime wrapper overhead):

- **`mode imp` (default):** Infers types and permissions at compile time,
  defaulting to `Read<T>`. Mutation or `borrow_mut` borrowing requires an explicit
  `Write<T>` annotation:

  ```cremona
  mode imp;
  var name = "Kenneth";          // inferred Read<String>
  var age: Write<Int32> = 20;    // explicit Write<Int32>
  ```

- **`mode exp`:** Requires both explicit types and explicit `Read<T>` /
  `Write<T>` permissions on `var` bindings, `global var` items, and
  non-reference function parameters:

  ```cremona
  mode exp;
  func main() {
      var name: Read<String> = "Kenneth";
      var age: Write<Int32> = 20;
      age = age + 1;
      println(name, age);
  }
  ```

See [docs/MIGRATION-0.8.0.md](docs/MIGRATION-0.8.0.md) and [docs/SYNTAX-SWIFT.md](docs/SYNTAX-SWIFT.md).

```cremona
#!/usr/bin/env cremona
var x = 40 + 2;
println(x);
```

Top-level `return n;` sets the exit status; `?` propagates through a
synthesized `Result<Int32, String>` main whose message prints to stderr on
failure. Statements clash with `fun main` (E0604, entry-only like that).

Functions, `if` expressions, loops, `guard`, `switch`, structs, vectors:

```cremona
func fib(n: Int32) -> Int32 {
    if n < 2 { n } else { fib(n - 1) + fib(n - 2) }
}

struct Point { x: Float64, y: Float64 }

println(fib(10))              // 55
var total: Write<Int32> = 0
for i in 1...5 {
    total += i                // 15
}
println(total)
var p = Point { x: 1.5, y: 2.5 }
println(p.x + p.y)            // 4
println(vec![1.0, 2.0, 3.0].len())  // 3
var o: Option<Int32> = Some(7)
println(switch o { case Some(x): x * 2, case None: 0 })  // 14
var idx = StringIndex.new()
println(idx.get_or_insert("a"))     // 0
println(idx.get("a"))               // Some(0)
println(idx.keys())                 // [a]
```

Types: `Int32`, `Int64`, `Float64`, `Bool`, `String`, `()` (Unit),
structs, enums, `Option<T>`, `Result<T, E>`, `Vec<T>`, `Mat`, `Factor`,
`StringIndex`, and safe references (`Reference<T>`, `MutableReference<T>` via `borrow(x)` / `borrow_mut(x)`) and raw pointers (`Pointer<T>` via `address(of: x)`), dereferenced with `.value` (optional `&`/`*` shorthands are also supported).
`println` handles primitives plus `Vec`/`Option`/`Result`/`Mat`/`Factor` of
printable types (`[1, 2]`, `Some(7)`/`None`, `Ok(1)`/`Err(e)`); `print`
remains as a deprecated alias (warns `W1002`).

Numeric literals take their type from context (`var n: Int64 = 1`); write
`1 as Int64` for an explicit conversion. The legacy suffixes `1i64`, `1i32`,
and `2.5f64` still parse but warn `W1006` and are removed in the next minor
release; `cremona fix` rewrites them automatically.

`StringIndex` is an ordered, string-keyed index, not a general `Map<K,V>`.
Keys are unique strings, insertion order is preserved, and `get` returns
`Option<Int64>`. Deletion, non-string keys, map literals, `idx[key]`, printing
the index itself, and join multimaps are out of scope.

Units of measure: annotate numeric bindings, parameters, and returns with
`@unit`. Same dimensions unify, scales convert silently (left side wins),
and `*`/`/` compose dimensions:

```cremona
fun speed(d: Float64 @m, t: Float64 @s): Float64 @m/s {
    d / t
}

println(speed(100.0, 9.58))   // 10.438413361169102
var v: Float64 @km/h = 72.0
var w: Float64 @m/s = v       // auto-scales: 20
println(w)
println(w * 10.0)             // (m/s) * s = m: 200
```

Dimensionless literals coerce (`d + 5.0` is meters); mismatched dimensions
are `E0201`, unknown units `E0401` (see `stdlib/units.cremona` for the known
units). `expr as @unit` asserts and converts explicitly.

Audited joins never silently drop rows: `frame_join_inner` / `frame_join_left`
return the frame plus its audit (matched / left-only / right-only counts),
and a missing key column is `Err`, not an empty frame:

```cremona no-test
var s = match (frame_join_inner(&l, "id", &r, "id")) { Ok(j) -> audit_summary(&j.audit), Err(e) -> e, };
println(s)  // matched=1 left_only=0 right_only=0 out=1
```

Frames can carry provenance: source hash plus transform log, printable
with any result (`stdlib/provenance.cremona`):

```cremona no-test
var p = provenance_of_text("demo", "a,b\n");
println(prov_report(&p))  // source=demo hash=6376667723524501508 ops=[]
```

Forward-mode autodiff via dual numbers (`stdlib/autodiff.cremona`): write the
loss once over `Dual`, seed each dimension, read `.d`. A logistic-regression
gradient descent in the suite is bit-identical to its Python reference:

```cremona no-test
println(sq(seed(vec![3.0], 0 as Int64)).d)  // d(x^2)/dx at 3 = 6
```

Deterministic parallelism: `par_sum(v, nthreads)` sums `Vec<Float64>` on a
thread pool with fixed blocks and ordered combining, so every thread count
gives bit-identical results (a fixture pins 1/2/3/4/8-thread agreement).

R-parity track (0.3.0): dense `Mat` matrices with LU-backed kernels
(`matmul`, `lu_solve`, `det`, `inverse`, `cholesky`, symmetric Jacobi
`eigen_*`, one-sided Jacobi `svd_*`; shape errors are `Result`, never
traps), `Factor` levels/codes with level verbs, `|>` pipes and dplyr-style
frame verbs (`frame_arrange`, `frame_mutate`/`frame_summarise` over a flat
`ColExpr`), layered `Plot` specs with facets and log scales, `map`/`filter`/
`fold`/`split_apply` over named functions, and pure-Cremona stdlib for strings
(`std::str`, incl. Thompson-NFA `std::re`), dates (`std::date`), distributions
(`std::dist`), modeling (`std::model`: formulas, `lm`, binomial `glm`), and
hypothesis tests (`std::infer`: t, chi-square, correlation, Mann-Whitney,
Fisher exact, hypergeometric):

```cremona
import std::frame::DynamicFrame;
import std::model::formula_parse;
import std::model::formula_new;
import std::model::model_frame;
import std::model::ModelFrame;
import std::model::lm;
import std::model::LmFit;

fun no_mf(): ModelFrame {
    return ModelFrame { x: mat_identity(1 as Int64), y: vec![0.0], names: vec![""] };
}

fun main() {
    var f = DynamicFrame { names: vec!["x", "y"], cols: vec![vec!["1", "2", "3"], vec!["2", "4", "5"]], nrows: 3 as Int64 };
    var fo = match (formula_parse("y ~ x")) { Some(v) -> v, None -> formula_new("?", vec!["?"]), };
    var mf = match (model_frame(&f, fo)) { Ok(v) -> v, Err(_) -> no_mf(), };
    var fit = match (lm(mf)) { Ok(v) -> v, Err(_) -> LmFit { coef: vec![0.0], se: vec![0.0], fitted: vec![0.0], resid: vec![0.0], r2: 0.0, sigma: 0.0, names: vec![""] }, };
    println(fit.coef)   // [0.66666666666666663, 1.5]
    println(fit.r2)     // 0.96428571428571419
}
```

Statistics track (0.3.0): one-way and model ANOVA (`f_cdf`, `anova_oneway`,
`anova_lm`), printable model summaries, and regression diagnostics (Cook's
distance, VIF, Durbin-Watson, Breusch-Pagan), all oracled against Python.
Categorical predictors auto-expand to treatment contrasts, and `wlm` fits
weighted least squares through the same pipeline:

```cremona no-test
import std::infer::anova_oneway;
var g1: Vec<Float64> = vec![1.0, 2.0, 3.0];
var g2: Vec<Float64> = vec![4.0, 5.0, 6.0];
let Some(a) = anova_oneway(vec![g1, g2]) else {
    println("need two groups");
    return 1;
};
println(a.f)  // 27
return 0;
```

Query and validation (0.3.0): a SQL subset over frames (`std::sql`:
SELECT/WHERE/GROUP BY/ORDER BY/LIMIT planning down to frame verbs),
Pandera-shaped validation contracts (`std::validate`), window verbs
(`Lag`/`Lead`/`RowNum`/`Cumsum`/`Rank` on `ColExpr`), wrangling
(`frame_cut`/`frame_qcut`/`frame_crosstab`/pivots), model selection
(`std::select`: splits, k-fold ids, AIC/BIC/AICc, jackknife, permutation),
causal helpers (`std::causal`: DiD, Wald 2SLS, propensity matching, HC0
robust SE), meta-analysis and adjustments (`std::meta`), feature
engineering (`std::features`), random test frames (`std::synth`), and
LaTeX/HTML model tables (`std::report`):

```cremona no-test
import std::sql::sql;
let Ok(q) = sql(&f, "SELECT g, SUM(x) FROM f GROUP BY g ORDER BY g") else {
    println("bad query");
    return 1;
};
println(q.cols[1 as Int64])  // per-group sums
return 0;
```

Typed frames and binary data (0.5.0): `TypedFrame` is the columnar
counterpart to `DynamicFrame`. It stores Int64, Float64, Bool, and String
columns as `Vec<Missing<T>>` and reuses the existing `Factor` representation,
so missing values are explicit and arithmetic never reads a sentinel. Strict
CSV/JSON loading rejects bad rows;
lenient loading reports a bounded number of bad rows; schema inference
covers the same primitive types. `tf_describe` and the stats helpers return
typed summaries, and `tf_to_dynamic`/`tf_from_dynamic` bridge to the existing
SQL, plotting, validation, and model paths without replacing them.

Grouping accepts multiple keys, keeps first-appearance group order, and
includes a missing-key group. Aggregations cover count, count non-missing,
missing count, sum, mean, min, max, variance, and standard deviation. Typed
joins support inner, left, right, and full; missing keys never match by
default, duplicate keys produce cartesian output, and colliding names get
deterministic suffixes. Grouped windows provide lag, lead, row number,
cumulative sum, and rank without changing row order.

Parquet and Arrow have narrow, dependency-free readers and writers. Readers
accept plain, uncompressed Parquet plus Snappy-compressed pages in the
supported subset, and primitive Arrow IPC with Int64, Float64, Bool, and
Utf8. Nested, dictionary-encoded, and compressed Arrow inputs are rejected
with `Err`. Writers emit one Parquet row group or one Arrow record batch and
write Factor columns as strings. Lazy plans are flat `Vec<PlanStep>` lists
with select, filter, summarise, join, arrange, and limit steps;
`lazy_collect` runs the plan and `lazy_explain` prints it. Lazy-lazy joins
are deferred.

```cremona no-test
import std::typed_csv::read_csv_typed_infer;
import std::typed_frame::tf_names;
import std::grouped::agg_count;
import std::grouped::agg_mean;
import std::grouped::agg_spec;
import std::grouped::tf_group_by;
import std::grouped::tf_summarise;

let Ok(t) = read_csv_typed_infer("cremona-tests/data/typed_infer.csv".clone(), true) else {
    println("bad csv");
    return 1;
};
let Ok(g) = tf_group_by(t, vec!["ok".clone()]) else {
    println("bad group");
    return 1;
};
var specs = vec![agg_spec("n".clone(), agg_count()), agg_spec("mean_score".clone(), agg_mean("score".clone()))];
let Ok(out) = tf_summarise(g, specs) else {
    println("bad summary");
    return 1;
};
println(tf_names(&out));
return 0;
```

Exact arithmetic and geometry are available in `std::integer`,
`std::bigint`, `std::rational`, `std::exact_linalg`,
`std::algebraic`, `std::geometry`, and `std::certificate`. They provide
overflow-aware integer helpers, arbitrary-precision signed integers, reduced
rationals, exact dense matrix operations, quadratic surds, rational-coordinate
distance checks, and finite root/count certificate verifiers. See
[`docs/exact_arithmetic.md`](docs/exact_arithmetic.md) for representation
limits and runnable fixtures; `std::algebraic` currently covers one
`Q(sqrt(d))` field at a time.

Sources come in three equivalent extensions (`.cremona`, `.vv`, `.vvt`,
resolved in that preference order), and the CLI includes `run --watch`
(re-run on change) plus a whitespace-normalizing `fmt`.

Ownership stays exact throughout (no GC): owned values move by value
(`push` mutates in place; `get`/indexing/`for` clone out); pass `.clone()`
to keep a copy. Method receivers borrow; `&T` borrows support field reads
but stored `&`-borrows freeze reassignment for the scope, so stdlib threads
state with `q = f(q)` move-plus-reassign and clones at divergence points.

Multi-file projects: the root is the entry file's directory:

```cremona no-test
// main.cremona
import math::double;
println(double(21))           // 42
```

```cremona no-test
// math.cremona
module math;

pub fun double(n: Int32): Int32 {
    n * 2
}
```

Cross-module access requires `pub` (default-private). Imports use `::`
(dotted imports are rejected); cycles and missing modules are compile errors.

Errors never panic the compiler. They carry file, position, code, and help:

```
error[E0205]: cannot assign through this place (immutable binding or shared reference) --> prog.cremona:3:5
  help: use `var` bindings and `&mut` for mutation
```

## CLI

| Command | Effect |
|---|---|
| `cremona check <file>` | Parse and analyse, no linking |
| `cremona build <file>` | Compile to `target/cremona/<name>` |
| `cremona run <file>` | Build, execute, exit with program status |
| `cremona run <file> -- args` | Run with script arguments in `args` |
| `cremona run --watch <file>` | Re-run on file change |
| `cremona fmt <file>` | Normalize whitespace and trailing newline |
| `cremona test [dir]` | Run the fixture suite (`cremona-tests` default) |
| `cremona new <name>` | Scaffold a single-dir project |
| `cremona repl` | Interactive session (definitions persist) |
| `cremona -e 'expr'` | Evaluate a scriptlet and print its value |
| `cremona --version` / `--help` | Version / usage |

`cremona run --hermetic` is a compile-time policy gate, not an OS sandbox:
it forces strict entry and denies subprocesses, environment reads, file I/O
(`read_file`, `read_file_limit`, `write_file`), and `sys_cwd`. It still does
not restrict network access or other host capabilities; use a container,
namespace, or similar OS policy for untrusted programs.

`std::` imports resolve only from the installed standard-library roots by
default. A project-local `std/` tree is ignored unless
`--allow-stdlib-shadow` is passed explicitly; `--hermetic` always ignores
that opt-in.

Exit codes: 0 success, 1 compilation failure, 2 usage error.

## Repository layout

```
crates/cremona_core/   lexer → parser → sema → ownership → C11 codegen
crates/cremona_cli/    check/build/run/test/new
cremona-tests/         fixture suite (compile-pass/fail, runtime, multi-file, …)
cremona-tests/data/    provenance-stamped CSV, JSON, Parquet, and Arrow fixtures
scripts/              deterministic fixture generators and binary fuzz smoke
examples/             small runnable programs
docs/implementation/  plans, architecture (ADR-001), gaps, test strategy
```

Pipeline: sources (`.cremona`, `.vv`, `.vvt` — equivalent, resolved in that
preference order) → tokens → AST → typed HIR → borrow-checked HIR →
C11 → system `cc` → native binary. Semantics live in the front end;
codegen is a thin lowering (an LLVM/Cranelift backend could replace it
without touching typing or ownership).

## Type-Directed Materialization and Bounded Storage

Cremona integrates collection construction, memory allocation strategy, storage capacity, ownership, and allocation-effect checking directly into the type system—with no garbage collector and no runtime wrapper overhead.

### 1. Type-Directed Materialization (TDM)

In Cremona, ordinary collection literals (`[10, 20, 30]`, `[]`, `[0.0; 8]`) are **storage-neutral descriptions** of their contents. Instead of requiring collection-specific macros such as `vec![]`, the compiler inspects the expected destination type and constructs elements directly into the target storage representation:

```cremona
region AudioArena(65536);

func main() {
    // Heap-allocated growable vector (default when unannotated)
    var numbers: Write<Vec<Int32>> = [10, 20, 30]

    // Fixed-rank 1D array
    var coords: Write<Array<Int32, 1>> = [10, 20, 30]

    // Inline stack-allocated bounded vector (capacity 4, zero heap allocation)
    var stack_buf: Write<Vec<Int32, Capacity<4>>> = [10, 20, 30]

    // Arena-backed vector in AudioArena
    var buffered: Write<Vec<Int32, AudioArena>> = [10, 20, 30]

    // Bounded arena-backed vector (preallocated to capacity 8 in AudioArena)
    var samples: Write<Vec<Float64, Capacity<8>, AudioArena>> = [0.1, 0.2, 0.3]

    // Inline stack-allocated bounded string
    var label: BoundedString<16> = "audio-ready"

    // Nested TDM: inner literals materialize directly to BoundedVec<Int32, 2>
    var grid: Vec<BoundedVec<Int32, 2>> = [[1, 2], [3, 4]]
}
```

Type-directed materialization also propagates across `if`/`else` branches, block tail expressions, `match`/`switch` arms, function returns, and equality comparisons (`label == "audio-ready"`). Legacy `vec![...]` syntax remains supported for compatibility.

### 2. Bounded Storage & Allocation Regions

Collection types can specify a compile-time capacity (`Capacity<N>`, or shorthand `BoundedVec<T, N>` / `BoundedString<N>`) and an allocation region (`Stack`, `Heap`, `Arena`, or a user-declared `region Name(bytes);`):

- **Compile-time capacity enforcement:** Literals exceeding `N` (e.g., `[1, 2, 3]` into `Capacity<2>`, or `"toolong"` into `BoundedString<4>`) are rejected at compile time (`E0201`).
- **Checked dynamic bounds:** Fixed-capacity collections never silently grow or `realloc` beyond `N`. `push` returns `Result<(), String>` (`Err` when full), and `pop`/`get` return `Option<T>`.
- **Storage placement follows the strategy:** `Vec<T, Capacity<N>>` (`BoundedVec<T, N>`) and `BoundedString<N>` use inline stack storage. `Vec<T, Capacity<N>, AudioArena>` preallocates its `N`-element buffer once inside the declared `AudioArena` slab (never stack-allocated, never reallocated).
- **Deterministic ownership:** Elements are moved into their destination storage without intermediate heap copies, and owned elements (`String`, structs, nested collections) are deterministically dropped on scope exit or `.clear()`.

### 3. Compile-Time Allocation Effects (`noalloc`)

Functions marked `noalloc` are statically verified by the compiler to perform zero heap or new region allocations, both directly and transitively through callees:

```cremona
region AudioArena(65536);

func generate_sample(i: Int32, gain: Float64) -> Float64 noalloc {
    gain * sin((i as Float64) * 0.25)
}

func process_audio(
    buffer: MutableReference<Vec<Float64, Capacity<8>, AudioArena>>,
    gain: Float64,
) noalloc {
    var scratch: Write<BoundedVec<Float64, 4>> = [0.0; 4]
    for i in 0..<8 {
        buffer[i] = generate_sample(i, gain)
    }
    var _r = scratch.push(buffer[0])
}
```

See [examples/realtime_audio.cremona](examples/realtime_audio.cremona) for a complete runnable example.

- **Allowed in `noalloc`:** Scalar/SIMD/math operations, `BoundedVec<T, N>` / `Vec<T, Capacity<N>>` / `BoundedString<N>` stack construction and methods, reading/mutating preallocated `Vec<T, Capacity<N>, Region>` buffers via `MutableReference<...>`, and calling other `noalloc` functions.
- **Rejected in `noalloc` (`E0703`):** Constructing `Vec<T>`, `Array<T, N>`, `ArrayD<T>`, `Mat`, `Map`, `Arena<T>`, or heap `String` values; `Vec.push`/`reserve`/`resize`; string concatenation; `Arena.alloc`; and calling any function not marked `noalloc`.
- **Scope note:** `noalloc` checking is modular and intraprocedural with explicit callee-contract propagation (callees must be annotated `noalloc`); it checks allocation effects at compile time with zero runtime overhead.

### 4. Comparison with Rust and Swift (and Why Not GC)

- **Compared to Garbage Collection:** GC defers reclamation to runtime tracing/pausing. Cremona frees owned values deterministically at scope exit and eliminates runtime allocation surprises altogether in `noalloc` regions.
- **Compared to Rust:** Rust achieves bounded/arena/no-alloc guarantees using separate crates (`heapless`, `bumpalo`) and collection-specific macros (`vec![]`), without a built-in language-level `noalloc` effect system. Cremona unifies `[...]` literal materialization, `Capacity<N>`, allocation regions, and `noalloc` checking inside the core compiler.
- **Compared to Swift:** Ordinary Swift `Array` uses heap-allocated copy-on-write storage and ARC, though Swift can implement preallocated real-time audio buffers using lower-level APIs (`UnsafeMutableBufferPointer`, custom storage classes). Cremona's advantage is bringing capacity, region selection, `Read`/`Write` permissions, and `noalloc` verification into one statically checked high-level type and effect system.

### 5. Practical Advantages

- **Real-time audio & DSP:** Preallocate buffers in a dedicated `AudioArena`, pass `MutableReference<...>` into `noalloc` callbacks, and guarantee zero allocation jitter at compile time.
- **Embedded & deterministic systems:** Use `BoundedVec<T, N>` and `BoundedString<N>` for fixed-memory stack execution with checked overflow (`Result`).
- **Scientific computing & performance-critical code:** Choose `Vec<T>`, `Array<T, 1>`, or region-backed `Vec<T, Arena>` at the type annotation without rewriting literal syntax.

## Testing

```sh
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
target/debug/cremona test cremona-tests --jobs 8   # generated C uses release flags
target/debug/cremona test --doc
python3 scripts/fuzz_binary_formats.py
```

See `docs/implementation/TEST_STRATEGY.md` for the gate policy and
`docs/implementation/IMPLEMENTATION_STATUS.md` for current totals.
Current gates: 246 Rust tests, 432/432 fixtures, 17/17 doc fences and
examples, 266 deterministic binary-mutation cases, and ASan/UBSan/LSan
clean on 88 typed-frame, binary-format, and lazy-plan fixtures.

## Match guards (active-pattern style)

Named recognizer functions plus `if` guards on match arms partition data
the way F# active patterns do (no special syntax needed):

```cremona no-test
fun is_even(n: Int64): Bool {
    n % (2 as Int64) == (0 as Int64)
}

match (v) {
    x if is_even(x) -> "even",
    x if x > (10 as Int64) -> "big",
    _ -> "other",
}
```

## Scope notes

- Single C translation unit per program; target is the local machine.
- File I/O (`read_file`/`write_file`), shell-out (`std::sys`, imp scripts
  only), plots (SVG), and `.vv`/`.vvt` sources all exist as of 0.3.0;
  0.4.0 adds violin, density, QQ, heatmap, and error-bar plots plus
  `PlotTheme` (accent/fg/grid/font size). Typed frames, multi-key grouping,
  typed joins and windows, narrow Parquet/Arrow readers and writers, and
  flat lazy plans exist as of 0.5.0.
  Still deferred: closures, traits, generics beyond the builtins, user
  FFI, macros, `Display` for user structs, lazy-lazy joins,
  inline `unsafe asm(...)`, `unsafe rust(...)`, and `unsafe kotlin(...)` (Kotlin/Native, zero JVM at runtime) are supported via explicit typed captures.
  nested/dictionary/compressed Parquet and Arrow, and a general `Map<K,V>`.
- `docs/implementation/SPECIFICATION_GAPS.md` records resolved ambiguities.
