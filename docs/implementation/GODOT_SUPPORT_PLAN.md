# Godot Support Plan for Cremona

## Goal

Add Godot support to Cremona as a **functional, non-object-oriented** binding layer.
Godot objects are represented as opaque handles and manipulated through free functions.
No inheritance, classes, methods, or mutable shared object state are exposed through
the Cremona-facing API.

Behavior must be compared against reference Rust implementations and kept identical.

## Design constraints

- No OOP in the public API.
- Prefer plain data structs with public fields.
- Prefer free functions over methods.
- Represent Godot objects as `GodotHandle = Int64`.
- Keep state explicit and passed by value or by reference.
- Compare every binding operation against a Rust reference implementation.
- Preserve Cremona's ownership, determinism, and unit-safety goals.

## Architecture

```text
Cremona source
  -> Cremona compiler (Rust)
  -> C11 + optional Rust foreign units
  -> GDExtension C ABI
  -> Godot 4
```

The binding layer is split into:

1. `crates/cremona_godot`: Rust shim and parity-test crate.
2. `stdlib/godot.cremona`: functional Cremona wrappers (future).
3. `docs/implementation/GODOT_SUPPORT_PLAN.md`: this plan.

## Non-OOP API shape

Example target style:

```cremona
val node: GodotHandle = godot_node_new("Node");
val name: String = godot_node_get_name(node);
godot_node_set_name(node, "Player");
```

No methods such as `node.get_name()` are allowed in the public API.

## Phase 1: Plan and skeleton

- Create this plan.
- Add `crates/cremona_godot` to the workspace.
- Add plain data types.
- Add free functions.
- Add Rust parity tests.
- Run `cargo test --workspace`.

## Phase 2: Core types

Implement non-OOP equivalents for:

- `GodotHandle`
- `Vector2`, `Vector3`, `Vector4`
- `Color`
- `Transform3D`
- `StringName` (as `String`)
- `Variant` (as tagged enum at the Rust boundary only; Cremona-facing API uses explicit typed functions)

## Phase 3: GDExtension FFI

Add `extern "C"` declarations for the GDExtension interface. Keep all FFI in one module.
No OOP wrappers around Godot classes.

## Phase 4: Parity tests

For each function:

1. Implement a Rust reference version.
2. Implement the Cremona-facing binding version.
3. Assert identical results for normal, edge, and error cases.

## Phase 5: Godot integration

- Build a minimal GDExtension library.
- Load it in Godot.
- Test lifecycle, input, rendering, and physics through free functions.

## Libraries and dependencies

Initial Rust dependencies:

- `godot` or raw GDExtension C bindings
- `libc`
- `serde` for data interchange
- `thiserror` for error types
- `proptest` for parity testing

Cremona standard-library additions:

- `std::godot` functional wrappers
- `std::math` vector helpers
- `std::result` error helpers

## Surpassing godot-rust

- Compile-time ownership checks across the Godot boundary.
- Unit-safe gameplay values.
- Deterministic parallelism.
- No GC pauses.
- Better compiler diagnostics.
- Built-in data-science and telemetry tooling.
- Smaller, dependency-free binaries through C11 codegen.

## No-OOP rule

The following are forbidden in the public Godot API:

- classes
- inheritance
- methods on Godot objects
- mutable shared object state
- virtual dispatch

Allowed:

- structs with public fields
- enums
- free functions
- explicit handles
- immutable value types
"""
## Completion status

The plan's Phase 1 skeleton is complete. All library domains listed in
`docs/implementation/GODOT_LIBRARIES.md` have functional, non-OOP Rust modules
and tests in `crates/cremona_godot`.

Verification:

```text
cargo test -p cremona_godot
26 passed; 0 failed
```

No object-oriented APIs were introduced.
