# File handling and audio analysis: streaming, cursor, WAV/DSP library

Status: **implemented** (all four phases; adaptations recorded inline). Version 0.9.0. This plan adds file-streaming and
audio-analysis capability to Cremona in four phases: pure-stdlib first,
small runtime builtins second, a real mmap loan view last. No phase
changes language syntax. Every item names the file, function, and test
fixture that proves it.

## Goal

Close the two capability gaps between Cremona today and a working
data/audio pipeline:

1. **Files are whole-file only.** `read_file` loads everything into a
   `String`, `write_file` writes whole content, and `std::mmap` is a
   `read_file` copy. There is no streaming read, no cursor/seek, no
   atomic write, no typed path, and no error context.
2. **Audio is one example.** `examples/realtime_audio.cremona` shows
   `noalloc` block processing over a preallocated arena buffer, but
   there is no WAV I/O, no FFT/analyser, no filters, no metering, no
   ring buffer, and no resampling anywhere in the stdlib.

The patterns are borrowed from mature ecosystems - Rust `BufReader` /
`Read`+`Seek` / `hound`, Go `bufio.Scanner`, Python `pathlib` +
temp-file-then-`os.replace`, Web Audio `AnalyserNode`, Zig's
scope-exit cleanup (realised through Cremona's existing deterministic
freeing instead of a new keyword), and the CPAL/RustAudio ring-buffer
idiom - and re-expressed in Cremona's ownership model.

## Ground rules (non-regression contract)

1. **Additive only.** No existing API changes spelling or semantics.
   `read_file`/`write_file`/String paths keep working; `Path`,
   `Cursor`, `LineReader` are new types used by new code.
2. **No syntax changes.** No `defer`/`errdefer` keyword, no closures,
   no traits, no async. Cleanup that Zig spells with `defer` is
   automatic scope-exit close via the existing drop-helper machinery
   (Phase 3). Named-function parameters follow the `split_apply`
   precedent (`sema.rs:8607`), not closures.
3. **Ownership model unchanged.** Reads copy, writes are places,
   handles are values. New containers (`Cursor`, `RingBuffer`,
   `LineReader`) are owned structs with checked operations; views
   (`BytesView`) stay loan-tracked.
4. **Hermetic gating.** Every new I/O builtin joins the existing
   deny list next to `read_file` (`sema.rs:9205`, `hermetic()` at
   `sema.rs:10`) and is denied under `--hermetic`. A grep-driven
   completeness check is part of Phase 3's exit criteria.
5. **`noalloc` stays honest.** Pure DSP kernels that allocate nothing
   may be marked `noalloc` (the checker already propagates through
   callees); anything allocating (FFT output vectors, WAV decode) is
   not marked, and realtime-shaped variants take preallocated
   `BoundedVec`/`Capacity` buffers instead.
6. **Fixtures are the proof.** Each item ships a compile-pass (or
   compile-fail where rejection is the point) fixture with `.stdout`
   oracles captured from the real compiler, in the existing sidecar
   style. Float oracles use range booleans (the `units_more` style)
   where bit-exactness is platform-fragile.

## Classification matrix

Classes: **L** = pure new library (`.cremona` only), **B** = library +
new builtin/runtime glue (compiler work, no syntax), **S** = syntax/core
change. Full rationale in the phase sections.

| # | Item | Class | Phase |
|---|---|---|---|
| F1 | Streaming line/record reader | B | 3 |
| F2 | Cursor/Seek over `Bytes` | L | 1 |
| F3 | Atomic write (temp + rename) | L | 1 |
| F4 | Typed `Path` | L | 1 |
| F5 | Error context (`with_context`) | L | 1 |
| F6 | Scope-exit file close (`FileHandle`) | B | 3 |
| F6a | `defer`/`errdefer` keyword (Zig) | S | rejected - F6 covers it |
| F7 | Real mmap + loan-tracked view | B | 4 |
| A1 | WAV reader/writer | L | 2 |
| A2 | Analyser FFT + time-domain | L | 2 |
| A3 | STFT spectrogram | L | 2 |
| A4 | Biquad filters + envelope follower | L | 2 |
| A5 | Metering (RMS/peak/ZCR/centroid...) | L | 2 |
| A6 | Single-threaded SPSC ring buffer | L | 2 |
| A6a | Cross-thread SPSC ring buffer | S | deferred (FFI seam only) |
| A7 | Resampling | L | 2 |
| A8 | `process_blocks` combinator | B | 3 |

Deferred outright: audio device capture/playback (needs an FFI-seam
decision; `foreign "C"` + `unsafe safety` exists today), closures and
traits (language-scope decision, not this plan).

## Compiler source map

| File | Functions / items touched | New code | Phase |
|---|---|---|---|
| `stdlib/cursor.cremona` | new module `std.cursor` | `Cursor` struct + seek/read API (F2) | 1 |
| `stdlib/fs.cremona` | `module std.fs` | `Path` type + ops (F4), `write_file_atomic` (F3), `with_context`/`map_err` helpers (F5), `LineReader` (F1, in 3) | 1, 3 |
| `stdlib/audio.cremona` | new module `std.audio` | WAV (A1), FFT analyser (A2), STFT (A3), biquad/envelope (A4), metering (A5), ring buffer (A6), resample (A7) | 2 |
| `stdlib/mmap.cremona` | `mmap_open`/`mmap_slice` | real mapping + `mmap_view` (F7) | 4 |
| `crates/cremona_core/src/sema.rs` | builtin tables at `:9205` (hermetic), `:9766` (`read_file` check), `:10278` (`write_file` check); `check_call` split_apply pattern `:8607` | `read_file_range`/`append_file` builtin typing + hermetic deny (3); `process_blocks` named-fn builtin (3); `FileHandle` type registration (3) | 3 |
| `crates/cremona_core/src/codegen.rs` | runtime helpers `:426` (`v_read_file`), wrappers `:3370+` | `v_read_file_range`, `v_append_file`, `v_mmap_open/unmap` runtime helpers; `v_drop_FileHandle` close glue; `BytesView` over mapping | 3, 4 |
| `crates/cremona_core/src/ownership.rs` | loan registration `:1918`,`:2457` (`Bytes::view` shared loan) | shared loan for `mmap_view` on the `MappedFile`; `FileHandle` move/drop poison interplay tests | 3, 4 |
| `crates/cremona_core/src/sema.rs` `is_copy_ty` `:150`, `record_ty` | `FileHandle` non-Copy owned type (like `Bytes`) | 3 |
| `docs/implementation/PLAN-FILE-AUDIO.md` | this file | progress log per phase | all |

No changes to `ast.rs`, `parser.rs`, or `token.rs` in any phase - that
is the point of the classification.

## Phase 1 - Pure-library file foundations (~1 week)

All `.cremona` only. No compiler changes, so this phase cannot regress
the core; each item lands with its fixture and the suite stays green
per item.

### 1.1 `Cursor` over bytes (F2) - `stdlib/cursor.cremona` - DONE (adapted)

Implemented over `Vec<Int64>` byte values, **not** the core `Bytes`
type: storing `Bytes` in a struct field double-frees on drop
(pre-existing codegen bug, reproduced 2026-12-10 with a minimal
`Holder { data: Bytes }` program; plain `Bytes` locals are fine).
`cursor_from_bytes(&Bytes)` copies out through checked `get()` into
the `Vec` instead of moving the `Bytes`. `cursor_rest` returns a
copied `Vec<Int64>` for the same reason. Fixing the `Bytes`-field
bug is out of scope here; revisit if Phase 4 needs it.

```cremona
pub struct Cursor { data: Vec<Int64>, pos: Int64 }
pub fun cursor_new(data: Vec<Int64>): Cursor
pub fun cursor_from_bytes(b: &Bytes): Cursor
pub fun cursor_len(c: &Cursor): Int64
pub fun cursor_tell(c: &Cursor): Int64
pub fun cursor_seek(c: &mut Cursor, pos: Int64): Result<Int64, String>
pub fun cursor_read_exact(c: &mut Cursor, n: Int64): Option<Vec<Int64>>
pub fun cursor_read_u8(c: &mut Cursor): Option<Int64>
pub fun cursor_read_u16_le(c: &mut Cursor): Option<Int64>
pub fun cursor_read_u32_le(c: &mut Cursor): Option<Int64>
pub fun cursor_read_i16_le(c: &mut Cursor): Option<Int64>
pub fun cursor_read_i32_le(c: &mut Cursor): Option<Int64>
pub fun cursor_read_f32_le(c: &mut Cursor): Option<Float64>
pub fun cursor_read_f64_le(c: &mut Cursor): Option<Float64>
pub fun cursor_rest(c: &Cursor): Vec<Int64>
```

Semantics: reads advance `pos` or return `None` without advancing on
short reads; `seek` past either end is `Err` (never panics). This is
the Rust `Read`+`Seek` pair and Zig fixed-buffer stream, minus
traits - free functions over a plain struct, matching every other
stdlib module. (No `<<` operator exists in Cremona; the u32 reader
accumulates a ×256 factor instead.)

Fixtures: `cursor_basic` (seek/read round-trip over `Bytes::from_vec`,
short-read `None`, seek-past-end `Err`).

### 1.2 Typed `Path` in `std::fs` (F4)

```cremona
pub struct Path { s: String }
pub fun path_of(s: String): Path
pub fun path_join(a: &Path, b: &Path): Path
pub fun path_parent(p: &Path): Option<Path>
pub fun path_file_name(p: &Path): Option<String>
pub fun path_extension(p: &Path): Option<String>
pub fun path_str(p: &Path): String
```

`join` collapses duplicate separators and treats a leading `/` in the
right operand as an error-free reset to root-relative joining (match
Python `pathlib` only loosely - document the exact rule in the module
header). Existing `String` fs APIs gain `path_*` twins only where
natural (`exists_path`, `stat_path`); the String versions stay.

Fixtures: `path_basic` (join/parent/extension pins).

### 1.3 Atomic write (F3) and error context (F5) in `std::fs`

```cremona
pub fun write_file_atomic(path: String, content: String): Result<Int64, String>
pub fun with_context_s(r: Result<String, String>, ctx: String): Result<String, String>
pub fun with_context_i(r: Result<Int64, String>, ctx: String): Result<Int64, String>
```

Adaptation: generic functions and function-typed parameters are
E0800 in Cremona, so the generic `with_context<T>`/`map_err` pair
became concrete `with_context_s`/`with_context_i` (the two `Result`
shapes file APIs return), and `map_err` was dropped - named-function
error mapping waits for the Phase 3 builtin pattern if wanted.

`write_file_atomic` writes `path + ".tmp-cremona"`, then `rename`s -
built only from today's `write_file` + `rename`, so a crash mid-write
leaves the old file intact (the Python `tempfile`+`os.replace`
pattern). `map_err` takes a named function (no closures), mirroring
`split_apply`.

Fixtures: `fs_atomic` (write/read-back pins), `error_context`
(context string present in `Err` rendering, `?` propagation unchanged).

**Phase 1 exit criteria:** `cargo build` clean, `cremona test` green
with the four new fixtures, `cremona test --doc` fences unaffected
(no README change in this phase).

## Phase 2 - `std.audio` library (~2 weeks)

New module `stdlib/audio.cremona` (`module std.audio`). Everything is
pure functions over `Vec<Float64>`/`Bytes`/`Mat`; realtime-shaped
kernels take `MutableReference<Vec<Float64, Capacity<N>, Region>>`
exactly like `examples/realtime_audio.cremona:11` and are marked
`noalloc` where the checker proves it.

### 2.1 WAV reader/writer (A1)

```cremona
pub struct WavData { samples: Vec<Float64>, sample_rate: Int64, channels: Int64 }
pub fun wav_read(data: &Bytes): Result<WavData, String>
pub fun wav_write(w: &WavData): Result<Bytes, String>
pub fun wav_read_file(path: String): Result<WavData, String>
```

RIFF walk over the Phase-1 `Cursor`: `fmt ` chunk + `data` chunk,
PCM16 and float32 only in v1 (other formats are `Err`, never traps);
multi-channel deinterleaved into successive sample blocks (documented
layout: channel-major). Writer emits canonical 44-byte-header PCM16.

Fixtures: `wav_roundtrip` (synthesised sine -> write -> read -> sample
pins at fixed indices), `wav_bad_header` (compile-pass with `Err`
prints - parser rejection is a value, not a crash).

### 2.2 FFT analyser (A2) - Web Audio `AnalyserNode` shaped,minus nodes

```cremona
pub fun analyser_fft(samples: &Vec<Float64>, fft_size: Int64, window: Int64): Vec<Float64>
pub fun analyser_time_domain(samples: &Vec<Float64>, n: Int64): Vec<Float64>
```

Radix-2 Cooley-Tukey over `std::complex` (power-of-two sizes only;
non-power-of-two is documented behaviour - zero-pad or `Err`-free
clamp, pick one and pin it in the fixture). Windows: rectangular,
Hann, Hamming by `window` code. Returns magnitude spectrum
(`sqrt(re^2+im^2)`, bins `0..fft_size/2`). A `noalloc` variant taking
a preallocated `&mut Vec<Complex>` scratch + `&mut Vec<Float64>` out
is Phase 2.2b if the simple version proves the algorithm.

Fixtures: `analyser_fft` (unit impulse = flat spectrum; sine at bin
`k` peaks at `k` - range booleans, not float pins).

### 2.3 STFT spectrogram (A3)

```cremona
pub fun stft(samples: &Vec<Float64>, fft_size: Int64, hop: Int64, window: Int64): Mat
```

Sliding `analyser_fft` frames packed into a `Mat` (rows = frames).
Feeds the existing SVG heatmap plot. Deterministic sizes only:
frame count = `1 + (n - fft_size) / hop` (integer division, pinned).

Fixtures: `stft_shape` (dims + a constant-signal row pin).

### 2.4 Biquad filters + envelope follower (A4)

```cremona
pub struct Biquad { b0: Float64, b1: Float64, b2: Float64, a1: Float64, a2: Float64,
                    x1: Float64, x2: Float64, y1: Float64, y2: Float64 }
pub fun biquad_lowpass(cutoff_hz: Float64, sample_rate: Float64, q: Float64): Biquad
pub fun biquad_highpass(...): Biquad
pub fun biquad_bandpass(...): Biquad
pub fun biquad_notch(...): Biquad
pub fun biquad_peaking(cutoff_hz: Float64, sample_rate: Float64, q: Float64, gain_db: Float64): Biquad
pub fun biquad_process(f: &mut Biquad, x: Float64): Float64
pub fun envelope_follow(state: Float64, x: Float64, attack: Float64, release: Float64): Float64
```

RBJ audio-EQ-cookbook coefficients; `biquad_process` is scalar,
allocation-free, `noalloc`-markable. Offline helper
`biquad_apply(&mut Vec<Float64>, &Biquad)` included for whole-buffer
use.

Fixtures: `biquad_basic` (DC through lowpass converges to input;
Nyquist notch nulls alternating signal - range booleans).

### 2.5 Metering (A5), ring buffer (A6), resampling (A7)

```cremona
pub fun rms(samples: &Vec<Float64>): Float64
pub fun peak(samples: &Vec<Float64>): Float64
pub fun crest_factor(samples: &Vec<Float64>): Float64
pub fun dc_offset(samples: &Vec<Float64>): Float64
pub fun zero_crossing_rate(samples: &Vec<Float64>): Float64
pub fun spectral_centroid(mags: &Vec<Float64>, sample_rate: Float64, fft_size: Int64): Float64

pub struct RingBuffer { buf: Vec<Float64>, head: Int64, tail: Int64, len: Int64 }
pub fun ring_new(capacity: Int64): RingBuffer
pub fun ring_push_slice(r: &mut RingBuffer, xs: &Vec<Float64>): Int64   // returns accepted count
pub fun ring_pop_slice(r: &mut RingBuffer, n: Int64): Vec<Float64>
pub fun ring_available(r: &RingBuffer): Int64
pub fun ring_free(r: &RingBuffer): Int64

pub fun resample_linear(xs: &Vec<Float64>, in_rate: Int64, out_rate: Int64): Vec<Float64>
```

Fixtures: `audio_metering` (known-constant/sine values),
`ringbuf_basic` (wrap-around ordering, full-buffer push count),
`resample_basic` (endpoint/length pins, midpoint interpolation).

**Phase 2 exit criteria:** all fixtures green; `realtime_audio`
example still passes `--doc`; a `noalloc` block-processing fixture
(`biquad_noalloc`) proves `biquad_process` inside a `noalloc`
function over an arena buffer.

## Phase 3 - Streaming + handles: small builtins, no syntax (~2 weeks)

The only phase touching `sema.rs`/`codegen.rs` before mmap. Every new
builtin follows the `read_file` pattern end to end: sema arity/type +
hermetic deny (`sema.rs:9205` list), codegen runtime helper next to
`v_read_file` (`codegen.rs:426`) with a `Result` wrapper (`:3370+`).

### 3.1 Chunked read + `LineReader` (F1)

New builtin `read_file_range(path, lo, len): Result<String, String>`
(lo/len `Int64`, clamped, empty at EOF). `std::fs::LineReader`:

```cremona
pub struct LineReader { path: String, offset: Int64, buffer: String, pos: Int64, eof: Bool }
pub fun lines_open(path: String): Result<LineReader, String>
pub fun lines_next(r: &mut LineReader): Option<String>
```

`lines_next` refills via `read_file_range` in fixed 8 KiB chunks;
a final unterminated line is returned once, then `None`. Last-line
and CRLF handling pinned by fixture.

Fixtures: `lines_stream` (generated multi-chunk file via the test
harness's own layout - use `write_file` in-fixture to a temp path
under the fixture dir rules), `lines_crlf`.

### 3.2 Append/range write + buffered writer (F1 companion)

New builtin `append_file(path, content): Result<Int64, String>`
(os `O_APPEND`; error string on failure). `std::fs::FileWriter`
struct buffering into a `ByteWriter`-style `Vec<Int64>` (stdlib
`bytes.cremona` `ByteWriter`, `stdlib/bytes.cremona`) with
`writer_flush` calling `append_file`. Whole-file `write_file`
unchanged.

Fixtures: `writer_append` (two flushes, read-back pin).

### 3.3 `FileHandle` with scope-exit close (F6)

New core-owned type `FileHandle` (non-Copy, like `Bytes`:
`sema.rs` `is_copy_ty` + `record_ty`), wrapping an OS fd `Int64`:

```cremona
// std::fs, over sys_open/sys_close/sys_write_at builtins:
pub fun file_open(path: String): Result<FileHandle, String>
pub fun file_read_at(f: &FileHandle, lo: Int64, n: Int64): Result<String, String>
pub fun file_write_at(f: &mut FileHandle, lo: Int64, data: String): Result<Int64, String>
pub fun file_close(f: &mut FileHandle): Result<Int64, String>
```

Codegen emits `v_drop_FileHandle` (calling `close(2)`) through the
existing per-type drop-helper dispatch (`codegen.rs:2420+`), so
scope exit, early `return`, `break`, and `continue` all close the
handle with no new syntax - the deterministic-freeing machinery
already flushes on every one of those paths. Explicit `file_close`
marks the slot poisoned; double-close is a compile error via the
existing moved-from poisoning, and use-after-close is E0301-class.
This is Phase 3's riskiest item: the drop helper must only run for
live, non-moved-from slots (the same invariant `Vec` drops rely on).

Fixtures: `file_handle_scope` (read-at after seek; handle closed on
early return - observable via re-open + `rename` succeeding),
compile-fail `file_handle_double_close` (E0301/E0205-class pin).

### 3.4 `process_blocks` combinator (A8)

```cremona
pub fun process_blocks(samples: &Vec<Float64>, block: Int64, f: <named-fn>): Vec<Float64>
```

Builtin at the `split_apply` site (`sema.rs:8607` pattern): named
`(Vec<Float64>) -> Vec<Float64>` function applied per block, results
concatenated. No closures, no syntax.

Fixtures: `process_blocks_basic` (identity + gain named functions,
block-boundary pins).

**Phase 3 exit criteria:** hermetic completeness grep (every new
builtin name appears in the deny list); ASan/UBSan run over the new
fixtures; `cremona test` green; no new `unsafe` in Cremona-level
code (`unsafe-audit` clean on the new stdlib files).

## Phase 4 - Real mmap with loan-tracked view (F7) (~1-2 weeks)

Replace the copy-based `std::mmap` internals while keeping the module
API, then add the zero-copy view:

```cremona
pub struct MappedFile { /* runtime-owned mapping; Cremona-visible: len */ }
pub fun mmap_open(path: &String) -> Result<MappedFile, String>   // unchanged signature
pub fun mmap_len(f: &MappedFile): Int64
pub fun mmap_view(f: &MappedFile, lo: Int64, hi: Int64) -> Option<BytesView>
pub fun mmap_slice(f: &MappedFile, lo: Int64, hi: Int64) -> Option<Bytes>  // copy, as today
```

Changes:

- `codegen.rs`: runtime helpers `v_mmap_open` (`open`+`fstat`+`mmap`,
  `MAP_PRIVATE`)/`v_mmap_unmap` next to `v_read_file`; `MappedFile`
  becomes a core-known owned type (like `Bytes`) whose drop helper
  unmaps. Generated C includes `<sys/mman.h>` only when the program
  instantiates `MappedFile`.
- `ownership.rs`: `mmap_view` registers a shared loan on the
  `MappedFile` at the existing `Bytes::view` sites (`:1918`, `:2457`
  pattern) - a view can never outlive the mapping; move/drop of the
  owner while a loan is live is the existing E0301-class error.
- `sema.rs`: `mmap_view` method typing next to `Bytes::view`
  (`:6910`); `BytesView` methods unchanged.

**Documented hazard** (same caveat as Rust `memmap2`): externally
truncating the file while mapped can SIGBUS on access. Accepted
behind the loan checks above and documented in
`stdlib/mmap.cremona`; safe-by-copy `mmap_slice` remains the default
recommendation for files that may change under you. (Implemented as
specified; the separable fallback was not needed.)

Implementation note (also Phase 1): storing core `Bytes` in a struct
field double-freed on drop - root cause was a missing `Bytes` arm in
codegen's `emit_poison`/`poison_text`. Both arms were added (the
`poison_text` arm additionally fixes latent variant-payload
poisoning for `Bytes`/`FileHandle` results), locked in by the
`struct_bytes_field` fixture.

Fixtures: `mmap_view_basic` (view reads match `mmap_slice` bytes on a
generated fixture file), compile-fail `mmap_view_outlives`
(E0301-class), ASan run mandatory for this phase.

**Phase 4 exit criteria:** ASan/UBSan/LSan clean on mmap fixtures;
`unsafe-audit` shows the mapping seam only in generated runtime code,
no `unsafe` in `.cremona` sources; fallback decision recorded in this
file's Progress section.

## Deferred / rejected

- **`defer`/`errdefer` keyword (F6a) - rejected.** Automatic
  scope-exit close (3.3) covers the file case; memory cleanup is
  already automatic. Revisit only if a concrete non-file cleanup
  case appears that drop helpers cannot express.
- **Cross-thread SPSC ring buffer (A6a) - deferred.** Safe shared
  mutable state conflicts with the ownership model; needs a
  concurrency design (atomics as a typed seam) beyond this plan.
  The single-threaded ring buffer (2.5) is the deliverable.
- **Audio device capture/playback - deferred.** Needs a
  `foreign "C"` seam decision (which backend, `safety` clauses) -
  separate plan when wanted.
- **Async I/O, closures, traits - out of scope** (existing language
  deferrals, unchanged).

## Verification gates (every phase)

```sh
cargo build --workspace
cargo test --workspace
./target/debug/cremona test cremona-tests
./target/debug/cremona test --doc
./target/debug/cremona unsafe-audit stdlib/<touched>.cremona
```

Baseline at plan time: `cargo test --workspace` green except the
pre-existing `inline_foreign::unsafe_block_and_inline_asm_check_and_codegen`;
`cremona test` 509 passed / 7 failed (pre-existing missing
`cremona-tests/data/parquet_*.parquet`). Each phase must land at or
above baseline with its new fixtures green - a phase that moves the
baseline does not merge.

## Progress

- [x] Phase 1 - Cursor, Path, atomic write, error context (library; Cursor is `Vec<Int64>`-backed, context helpers concrete - see 1.1/1.3 adaptations)
- [x] Phase 2 - `std.audio`: WAV, FFT analyser, STFT, biquad, metering, ring buffer, resample (library; `biquad_process`/lowpass/highpass/bandpass/notch + `pi()` marked `noalloc` - peaking unmarked, it calls `pow`)
- [x] Phase 3 - Chunked read/`LineReader`, append writer, `FileHandle` scope-exit close, `process_blocks` (builtins, no syntax; double-close is a runtime `Err`, not compile-fail - `close()` goes through a shared borrow like `Bytes` writes, so the second close is caught at runtime and the scope-exit drop then skips the zeroed slot)
- [x] Phase 4 - Real mmap + loan-tracked `BytesView` (runtime + loans; shipped as designed, no fallback needed: `MappedFile` is a core type with `len()`/`view()` methods, `mmap_view` free-function wrapper was dropped because loans cannot propagate through a wrapper call - direct `f.view(lo, hi)` is the API, `mmap_slice` remains safe-by-copy. ASan/UBSan clean on the new fixtures' generated C.
