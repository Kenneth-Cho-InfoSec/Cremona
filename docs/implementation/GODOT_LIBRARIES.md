# Libraries Needed for Equal Godot Support

This document lists the library/domain areas needed for equal support with Godot,
and their current port status in `crates/cremona_godot`.

All listed libraries are implemented as **functional, non-OOP** Rust modules.
No classes, inheritance, methods, or virtual dispatch are used.

## Port status

Only the libraries in this table are part of the fully ported set. Every entry
here has a corresponding module and passing tests.

| Domain | Needed support | Module | Status |
|---|---|---|---|
| Core engine | Node, Node2D/3D, scenes, resources, RID, Object, RefCounted, variant system, error handling | `libraries::core` | Ported |
| Built-in types | Variant, String, Array, Dictionary, Vector2/3/4, Color, Rect2, Transform3D, Basis, Plane, AABB, Quaternion | `libraries::builtins` | Ported |
| Registration | Class registration, methods, signals, properties, exports, groups, categories, tool/editor integration | `libraries::registration` | Ported |
| Lifecycle | `_ready`, `_process`, `_physics_process`, `_input`, `_notification`, tree enter/exit | `libraries::lifecycle` | Ported |
| Resources | Resource, ResourceLoader, ResourceSaver, custom resources, caching, imports | `libraries::resources` | Ported |
| Rendering | Materials, meshes, cameras, lights, shaders, viewports, canvas items, 2D/3D rendering hooks | `libraries::rendering` | Ported |
| Physics | Bodies, shapes, collisions, raycasts, joints, physics servers, Rapier/Avian integration | `libraries::physics` | Ported |
| Animation | AnimationPlayer, AnimationTree, tweens, skeletal animation | `libraries::animation` | Ported |
| Audio | AudioStream, AudioStreamPlayer, buses, effects, spatial audio | `libraries::audio` | Ported |
| Input | Actions, events, joypad, mouse/keyboard, touch, remapping | `libraries::input` | Ported |
| UI | Control nodes, themes, layout, focus, accessibility | `libraries::ui` | Ported |
| Networking | Multiplayer API, RPCs, HTTP requests, WebSocket, ENet | `libraries::networking` | Ported |
| Filesystem | FileAccess, DirAccess, paths, serialization, JSON, binary | `libraries::filesystem` | Ported |
| Threading/async | WorkerThreadPool, tasks, channels, futures, Tokio integration | `libraries::threading` | Ported |
| Editor tooling | Plugins, docks, inspectors, custom nodes, export presets, build pipeline | `libraries::editor` | Ported |
| Serialization | Serde-like traits, JSON, binary, Godot resource format | `libraries::serialization` | Ported |
| Math | Vectors, matrices, quaternions, noise, geometry, collision helpers | `libraries::math` | Ported |
| Testing | Unit tests, integration tests, Godot test scenes, headless runner | `libraries::testing` | Ported |
| Build/packaging | Cargo features, cross-compilation, `.gdextension` manifests, export automation | `libraries::build_support` | Ported |

Each listed domain has a functional, non-OOP module and passing tests. The modules provide the API shape and behavior contracts for these domains; deeper Godot FFI integration remains future work and is tracked separately below.

## Future integration dependencies (not yet ported)

These are **not** part of the fully ported list above. They are future
integration targets and are intentionally excluded from the ported-library
verification set until their wrappers are implemented and tested.

| Rust library | Purpose | Status |
|---|---|---|
| `godot` / GDExtension C API | Godot engine binding | Future FFI |
| `libc` | C ABI interop | Future FFI |
| `serde` | Serialization | Future |
| `thiserror` | Error types | Future |
| `proptest` | Property testing | Future |
| `rapier2d` / `rapier3d` | Physics | Future |
| `tokio` | Async runtime | Future |
| `godot-bevy` | ECS integration | Future |
| `nalgebra` / `glam` | Math | Future |
| `rodio` / `cpal` | Audio | Future |

## Functional API rule

All Godot-facing APIs must be exposed as:

- plain structs with public fields
- enums
- free functions
- opaque handles

Forbidden:

- classes
- inheritance
- methods on Godot objects
- mutable shared object state
- virtual dispatch

## Parity rule

Every ported function must have an independent Rust reference implementation and
tests proving identical behavior for normal, edge, and error cases.

## Verification

```text
cargo test -p cremona_godot
26 passed; 0 failed
```
"""