# Cremona

<p align="center">
  <img src="docs/logo.png" width="250" alt="Cremona logo">
</p>

Cremona is a small, safe, compiled language for data work. It compiles to
native binaries through C11, with no garbage collector and no runtime:
owned values live in exactly one slot and are freed deterministically at
scope exit. Write the same small scripts you would prototype in an
interpreted statistics environment - means, models, simulations - but
checked before they run and shipped as dependency-free binaries.

**Current release: 0.9.0** - native C11 output, borrow-checked ownership,
typed frames and modeling, safe APIs in place of `unsafe`,
compile-time allocation control (`noalloc`), and WebAssembly
targets (`--target wasm32-wasi`, `wasm32-wasip2` with networking
and TLS, and `wasm32-wasip1-threads`).

## Quick start

Prerequisites: stable Rust and a C compiler (GCC works out of the box;
`CREMONA_CC` overrides detection).

```sh
cargo build --workspace                    # compiler at target/debug/cremona
./target/debug/cremona run examples/hello.cremona
```

```cremona
println("hello, cremona")
```

```text
hello, cremona
```

## Features

- **Compiled, no GC, no runtime.** The frontend type-checks and
  borrow-checks, emits one C11 translation unit, and a system C compiler
  builds the native binary. Memory is freed deterministically at scope
  exit on every path, including early `return`.
- **Ownership you can read.** Bindings use `var` with compile-time
  permissions: `Read<T>` (immutable, default) and `Write<T>` (mutable).
  Safe borrows are `Reference<T>` / `MutableReference<T>` via `borrow(x)` /
  `borrow_mut(x)`, distinct from raw `Pointer<T>` via `address(of: x)`,
  all dereferenced with `.value`. Classic `&T` / `*T` shorthands still work.
- **Built for data work.** Dynamic and typed frames, SQL over frames,
  formulas with `lm` / binomial `glm`, ANOVA and regression diagnostics,
  distributions and hypothesis tests, Parquet/Arrow subsets, lazy plans,
  and SVG plots - 57 stdlib modules, no external dependencies.
- **Safe APIs instead of `unsafe`.** Bounds-checked `Bytes` / `BytesView`,
  typed `Map<K, V>`, `Arena<T>` / `Idx<T>` handles, bounds-checked SIMD
  (`F64x4`, `I32x8`), and safe `os` / `time` / `mmap` / `graph` modules.
  Raw `unsafe` blocks must carry an `unsafe safety "..."` clause and can
  be listed with `cremona unsafe-audit` or rejected with `--deny-unsafe`.
- **Allocation as a type-level choice.** Collection literals materialize
  directly into their destination storage (type-directed materialization),
  capacities are compile-time checked (`Capacity<N>`, `BoundedVec<T, N>`,
  `BoundedString<N>`), values can live in named regions, and `noalloc`
  functions are verified to allocate nothing, transitively.
- **Tooling included.** `check`, `lint`, `fmt`, `fix`, `doc`, `tree`,
  `repl`, and a fixture test runner - no separate toolchain needed.

## Language tour

Script mode is the default (`mode imp`): the entry file runs top-level
statements directly, and a shebang line works for direct execution.
`mode exp;` opts into strict mode, requiring explicit types and
`Read<T>` / `Write<T>` permissions on bindings and parameters:

```cremona
mode exp;
fun main() {
    var name: Read<String> = "Kenneth"
    var age: Write<Int32> = 20
    age = age + 1
    println(name)
    println(age)
}
```

```text
Kenneth
21
```

Functions, structs, vectors, loops, and matching:

```cremona
fun fib(n: Int32): Int32 {
    if n < 2 { n } else { fib(n - 1) + fib(n - 2) }
}

struct Point { x: Float64, y: Float64 }

fun main() {
    println(fib(10))
    var total: Write<Int32> = 0
    for i in 1...5 {
        total += i
    }
    println(total)
    var p = Point { x: 1.5, y: 2.5 }
    println(p.x + p.y)
    println(vec![1.0, 2.0, 3.0].len())
    var o: Option<Int32> = Some(7)
    println(switch o { case Some(x): x * 2, case None: 0 })
    var idx = StringIndex.new()
    println(idx.get_or_insert("a"))
    println(idx.get("a"))
    println(idx.keys())
}
```

```text
55
15
4
3
14
0
Some(0)
[a]
```

Types: `Int32`, `Int64`, `Float64`, `Bool`, `String`, `()` (Unit),
structs, enums, `Option<T>`, `Result<T, E>`, `Vec<T>`, `Mat`, `Factor`,
`StringIndex`, and the reference/pointer types above. `println` handles
primitives plus `Vec` / `Option` / `Result` / `Mat` / `Factor` of printable
types (`[1, 2]`, `Some(7)` / `None`, `Ok(1)` / `Err(e)`).

Early exit with `guard`, and multi-way branching with `switch`
(arms can carry `where` guards):

```cremona
fun classify(score: Int32): String {
    guard score >= 0 and score <= 100 else {
        return "invalid"
    }
    switch score {
        case 100:
            "perfect"
        case s where s >= 90:
            "excellent"
        default:
            "passing"
    }
}

fun main() {
    println(classify(100))
    println(classify(95))
    println(classify(40))
    println(classify(140))
}
```

```text
perfect
excellent
passing
invalid
```

Safe borrows are checked at compile time - no aliasing mutable references,
no dangling borrows:

```cremona
fun increment(target: MutableReference<Int32>) {
    target.value = target.value + 1
}

fun main() {
    var x: Write<Int32> = 10
    var r: Reference<Int32> = borrow(x)
    println(r.value)
    var m: MutableReference<Int32> = borrow_mut(x)
    increment(m)
    println(x)
}
```

```text
10
11
```

Numeric literals take their type from context (`var n: Int64 = 1`); write
`1 as Int64` for an explicit conversion. Legacy suffixes `1i64`, `1i32`,
and `2.5f64` still parse but warn `W1006`; `cremona fix` rewrites them.
See [docs/MIGRATION-0.8.0.md](docs/MIGRATION-0.8.0.md) and
[docs/SYNTAX-SWIFT.md](docs/SYNTAX-SWIFT.md) for the 0.8.0 syntax.

## Safer than `unsafe`: checked byte access

Reading a length-prefixed packet is a classic place to reach for raw
pointers. In Cremona the checked path is the short path - bounds-checked
reads return `Option`, and an out-of-range read is `None`, never UB:

```cremona
fun read_len(buf: Reference<Bytes>): Option<Int64> {
    buf.value.u16_le(0)
}

fun main() {
    var bytes: Vec<Int64> = vec![3, 0, 65]
    var b = Bytes.from_vec(&bytes)
    println(read_len(borrow(b)))
    println(b.get(2))
}
```

```text
Some(3)
Some(65)
```

The same pattern covers `u8`/`u32_le`/`f64_le` reads, zero-copy
`BytesView` slices via `view(lo, hi)`, typed `Map` operations, arena
handles for graphs, and SIMD load/store. Run `cremona unsafe-audit <file>`
to list any remaining `unsafe` sites, or compile with `--deny-unsafe`
to forbid them entirely.

## Data work: fitting a model

Formulas, frames, and linear models from the standard library (classic
`fun` / `match` syntax remains supported alongside the tour syntax):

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
    println(fit.coef)
    println(fit.r2)
}
```

```text
[0.66666666666666663, 1.5]
0.96428571428571419
```

Beyond `lm`: binomial `glm`, weighted fits, ANOVA, Cook's distance, VIF,
Durbin-Watson, Breusch-Pagan diagnostics, dense `Mat` kernels
(`matmul`, `lu_solve`, `det`, `inverse`, `cholesky`, `eigen_*`, `svd_*` -
shape errors are `Result`, never traps), audited joins that report
matched/left-only/right-only row counts, SQL subset planning, validation
contracts, multi-key grouping, typed joins and windows, forward-mode
autodiff over dual numbers, and deterministic parallel sums. Exact
arithmetic and geometry live in `std::integer`, `std::bigint`,
`std::rational`, `std::exact_linalg`, `std::algebraic`, and
`std::geometry` (see [docs/exact_arithmetic.md](docs/exact_arithmetic.md)).

## Allocation control

Collection literals are storage-neutral: the destination type decides
where they live. The same `[10, 20, 30]` can be a heap `Vec`, a bounded
stack vector that can never grow past its capacity, or a preallocated
buffer inside a named region - and `noalloc` functions are checked to
allocate nothing at all:

```cremona
region AudioArena(65536);

fun main() {
    var numbers: Write<Vec<Int32>> = [10, 20, 30]
    var stack_buf: Write<Vec<Int32, Capacity<4>>> = [10, 20, 30]
    var samples: Write<Vec<Float64, Capacity<8>, AudioArena>> = [0.1, 0.2, 0.3]
    println(numbers.len())
    println(stack_buf.len())
    println(samples.len())
    var label: Write<BoundedString<16>> = "audio-ready"
    println(label)
}
```

```text
3
3
3
audio-ready
```

See [examples/realtime_audio.cremona](examples/realtime_audio.cremona)
for a complete `noalloc` audio-processing example.

## Command line

| Command | Effect |
|---|---|
| `cremona check <file>` | Parse and analyse, no linking |
| `cremona build <file>` | Compile to `target/cremona/<name>` |
| `cremona run <file>` | Build, execute, exit with program status |
| `cremona run <file> -- args` | Run with script arguments in `args` |
| `cremona test [dir]` | Run the fixture suite (`cremona-tests` default) |
| `cremona test --doc` | Run every README fence plus `examples/` |
| `cremona lint <file> [--json]` | Static lint checks (unused/shadow/unreachable) |
| `cremona fmt <file>` | Normalize whitespace and trailing newline |
| `cremona fix <file>` | Auto-apply machine-applicable lints |
| `cremona unsafe-audit <file> [--json]` | List unsafe sites + safety clauses |
| `cremona explain <code>` | Explain a diagnostic code (e.g. `E0302`) |
| `cremona new <name>` | Scaffold a single-dir project |
| `cremona repl` | Interactive session (definitions persist) |
| `cremona -e 'expr'` | Evaluate a scriptlet and print its value |

Exit codes: 0 success, 1 compilation failure, 2 usage error.
`--deny-unsafe`, `--profile dev|release`, `--target <triple>`,
`--offline`, and `run --hermetic` (denies subprocess, environment, and
file I/O at compile time) are accepted where relevant; run
`cremona --help` for the full list. Sources may use `.cremona`, `.vv`,
or `.vvt` extensions interchangeably.

## WebAssembly

Build for `wasm32-wasi` (requires wasi-sdk's clang on PATH or in
`~/wasi-sdk` / `/opt/wasi-sdk`, and Wasmtime to run):

```sh
cremona --target wasm32-wasi build examples/hello.cremona
wasmtime target/cremona/hello.wasm   # hello, cremona
```

Supported: pure compute + preopened filesystem (`std::fs`, file
reads/writes), clocks, randomness, `std.mmap` (copy fallback),
sequential `par_*` kernels, and static foreign archives via
`CREMONA_WASM_FOREIGN_ARCHIVES=libfoo.a` (wasi `.a` files).
Build for `wasm32-wasip2` instead when you need networking:
`std.net` and `std.http` work there (Wasmtime needs
`-Sinherit-network -Sallow-ip-name-lookup`, which `cremona run`
adds automatically; `cremona --target wasm32-wasip2 run`).

Unavailable on wasm (compile-time error E0801): networking on
wasip1 (`std.net`/`std.http`), subprocesses
(`std::sys::run`/`capture`), TLS on wasip1, sqlite/zlib
(dlopen-based), inline asm/foreign code, and dynamic loading.
TLS (`std.tls`) works natively and on wasip2 when OpenSSL wasi
archives are supplied via `CREMONA_WASM_OPENSSL_DIR` (build them
with `scripts/wasm_openssl_build.sh`). Threads: sequential
fallbacks on p1/p2; `--target wasm32-wasip1-threads` builds real
pthread kernels but needs a custom thread-spawn host
(`scripts/wasm_thread_host.py`) since the wasmtime CLI provides
none. Kernels can be exported for reactor/component/browser
linking with `--export <fun>` (repeatable; emits a stable
`cremona_export_<fun>` symbol); on wasm32-wasip2 the CLI then
builds a component directly (synthesized WIT world
`cremona:kernel/kernel`). See `scripts/wasm_component_spike.sh`,
`scripts/wasm_browser_spike.sh`, and
`docs/implementation/PLAN-WASM.md`.

## Standard library

57 modules under `stdlib/`, imported as `std::<module>::<item>` - for
example `std::frame` (selection, audited joins, windows, pivots),
`std::typed_frame` / `std::typed_csv` / `std::grouped` (typed columns,
explicit missing values), `std::model`, `std::infer`, `std::dist`,
`std::stats`, `std::sql`, `std::validate`, `std::csv`, `std::arrow`,
`std::parquet`, `std::lazy` (flat lazy plans), `std::plot` (static SVG),
`std::str`, `std::re` (Thompson-NFA regex), `std::math`, `std::linalg`,
`std::autodiff`, `std::date`, `std::time`, `std::complex`, `std::units`
(compile-time `@unit` checking), `std::bytes`, `std::mmap`, `std::os`,
`std::graph`, and `std::sys` (imp scripts only). Runnable tours live in
`examples/` (notably `showcase.cremona`); run `cremona test --doc` to
verify them all.

## Building and testing

```sh
cargo build --workspace
cargo test --workspace
./target/debug/cremona test cremona-tests
./target/debug/cremona test --doc
```

The fixture suite builds and executes every `.cremona` file under
`cremona-tests/`, pinning expected output/status/error with `.stdout`,
`.exit`, and `.error` sidecars. Adding a test means adding files - one
`.cremona` plus its sidecars, no registration step. See
`docs/implementation/TEST_STRATEGY.md` for gate policy.

## Repository layout

```text
crates/cremona_core/   lexer -> parser -> sema -> ownership -> C11 codegen
crates/cremona_cli/    check/build/run/test/new/lint/fmt/...
stdlib/                57 standard-library modules (.cremona)
examples/              small runnable programs
cremona-tests/         fixture suite (compile-pass/fail, runtime, multi-file)
docs/implementation/   plans, architecture, gaps, test strategy
scripts/               deterministic fixture generators, binary fuzz smoke
```

Pipeline: sources -> tokens -> AST -> typed HIR -> borrow-checked HIR ->
C11 -> system `cc` -> native binary. Semantics live in the frontend;
codegen is a thin lowering.

## Scope notes

- One C translation unit per program; the target is the local machine.
- Parquet/Arrow support is a documented primitive subset: nested,
  dictionary-encoded, and compressed inputs are rejected with `Err`.
- Lazy-lazy joins are deferred; flat lazy plans join materialized frames.
- `StringIndex` is an ordered string-keyed index (insertion order,
  `get` returns `Option<Int64>`), not a general `Map<K, V>` - prefer the
  typed `Map` for new code.
- `docs/implementation/SPECIFICATION_GAPS.md` records resolved ambiguities
  and known limits.

## License

Licensed under the Mozilla Public License, version 2.0. See [LICENSE](LICENSE).
