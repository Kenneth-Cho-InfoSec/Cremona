# Library-resolvable friction items - plan and implementation

Status: **implemented** (see Progress). Source list:
`COMPILER-FRICTION.md` section A. Everything here is `.cremona`
library code - no compiler or syntax changes.

## Ground rules

1. Additive APIs only; existing signatures/behaviour unchanged
   (except `file_close`, item 2, whose by-value signature is the
   fix itself - the only caller is the new fixture).
2. Follow each module's existing style (signatures, `Write<>`
   annotations, clone discipline).
3. Every item lands with a compile-pass fixture whose `.stdout` is
   captured from the real compiler; SHA-256 vectors cross-checked
   against `hashlib`. Network behaviour (http end-to-end) is verified
   by live runs, not fixtures (suite must stay deterministic).
4. Gates per item: `cargo build`, targeted fixture run, then the
   full suite at the end (`cargo test --workspace`,
   `cremona test`, `cremona test --doc` fences).

## Items

### 1. Masked 32-bit shifts in `std::bit` (was: no `<<` operator)

`lshift`/`rshift` (64-bit) already exist. Add `lshift32`/`rshift32`
masked to 32 bits - the missing shapes SHA-256 needs.
Fixture: `bit_shifts32`.

### 2. `file_close` by value (`std::fs`)

Signature `&FileHandle` → `FileHandle` (move). A second close is
then use-after-move (E0301) at compile time instead of runtime
`Err`; scope-exit drop still closes un-closed handles.
Fixtures: `file_handle_scope` updated (single close by value),
compile-fail `file_close_twice` (E0301).

### 3. String find/split in `std::str`

`str_find`/`str_find_from` (byte index or -1, built on the existing
`str_match_at`), `StrSplit` struct + `str_split_once` →
`Option<StrSplit>`, `str_split` → `Vec<String>` (Python-style:
empty fields kept; empty separator returns the whole string once).
Fixture: `str_find_split`.

### 4. `TcpLineReader` in `std::net`

`TcpStream` field is an `fd: Int64` in a plain struct, so the
reader owns the stream: `tcp_lines_new(stream)`, `tcp_lines_next`
(`Option<String>`, `\n` stripped, `\r` stripped like file lines),
`tcp_lines_into_stream` (hand the `TcpStream` back). Chunked
`tcp_read` refills exactly like `std.fs::LineReader`.
Fixture: none offline (needs a socket) - verified live against a
local `cremona`-served or `nc`-fed stream; compile-checked via an
examples-style run in Progress notes.

### 5. Pure-Cremona SHA-256 in new `std.hash`

`sha256_hex(data: &Vec<Int64>) -> String` and
`sha256_str(s: &String) -> String` (hex, lowercase). Standard
padding/Merkle-Damgard over u32-held-in-Int64 words using `bit_*`
builtins. Vectors: empty, `abc`, NIST 56-byte message (two-block
padding boundary).
Fixture: `sha256_vectors` (values cross-checked with `hashlib`).

### 6. `std.http` over `std::net`

`http_get(url) -> Result<HttpResponse, String>` for `http://` URLs:
status line, headers (`Vec<String>` raw lines), body; dechunking for
`Transfer-Encoding: chunked` (pure helper `http_dechunk` over a
`String`, fixture-tested offline); redirect following
(301/302/303/307/308, absolute and path-absolute `Location`, max 5).
Raw read loop reuses the Phase-3 pattern (no TLS - compiler item).
Fixtures: `http_dechunk` (canned chunked bodies). Live run against
`http://example.com/` recorded in Progress.

### 7. Stdlib W1003 cleanup

Scripted removal of needless `as Int64`/`as Int32` literals across
`stdlib/*.cremona` (context pinning already supplies the type),
then full-suite verification; per-file revert if inference breaks.
Exit criterion: importing stdlib modules in a probe program emits
no W1003 from stdlib files.

### 8. Dialect migration (touched modules)

Modules touched by this plan (`bit`, `str`, `net`, `fs`, `hash`,
`http`) are written/migrated in current syntax where the change is
mechanical (`cremona fmt` conversion of legacy `&`/`*` forms);
remaining stdlib modules migrate opportunistically as they are
touched. Not a big-bang rewrite.

Implementation notes (deviations from the sketch above, all forced
by the actual compiler and verified by fixtures):

- Item 7 was done span-targeted, not blanket: blanket removal of
  `N as Int64` broke 103 fixtures (literal typing is
  context-dependent). Removal only at exact W1003 spans removed
  2704 casts with the suite green throughout; a re-sweep per module
  confirms **0 W1003 warnings remain from stdlib files**.
- Item 8 used `cremona fmt` for the touched modules
  (`bit`, `str`, `net`, `fs`, `cursor`, `audio`, `hash`, `http`,
  `mmap`). That exposed a fmt bug - `vec![]` was rewritten to
  `vecnot []` - fixed in `fmt.rs` (bang followed by `[` is the
  macro, not logical not). Follow-up sweep then migrated **all**
  remaining stdlib modules the same way: 0 `pub fun `/`fun `
  declarations remain (487 `func`), every module probe-compiles,
  and the full suite is unchanged (533 passed / 7 pre-existing).

## Progress

- [x] 1. `std.bit` masked 32-bit shifts
- [x] 2. `file_close` by value (+ fixtures)
- [x] 3. `std.str` find/split
- [x] 4. `std.net` `TcpLineReader`
- [x] 5. `std.hash` SHA-256
- [x] 6. `std.http` GET/dechunk/redirects
- [x] 7. Stdlib W1003 cleanup
- [x] 8. Dialect migration for touched modules (completed for the whole stdlib in the follow-up sweep)
