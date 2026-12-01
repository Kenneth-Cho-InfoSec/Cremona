# Android ecosystem port plan for Cremona

This is the implementation plan for supporting fully native Android applications
written in Cremona. It is intentionally phased: the first phase makes a
minimal native activity buildable, while later phases add bindings, graphics,
audio, input, packaging, and testing.

## Current baseline

- Cremona compiles to C11 and can cross-compile with `--target` or
  `CREMONA_CC`.
- Cremona supports `unsafe rust { ... }` and `unsafe kotlin { ... }` blocks,
  which can contain arbitrary foreign items and entry points.
- Cremona does **not** yet support `extern` declarations, shared-library output,
  or Android-specific build/packaging commands.
- The Android NDK and SDK are available locally under
  `/home/kenneth/toolchain/android-sdk`.

## Phase 0: native shared-library build path

Goal: compile a Cremona program into an Android `.so` loadable by
`NativeActivity`.

Deliverables:

- Add a CLI mode or documented manual flow for producing a shared object:
  - `cremona build --shared` or `cremona build --crate-type cdylib`
  - link the generated C object plus inline Rust/Kotlin staticlibs with
    `clang -shared`
- Add target presets for Android ABIs:
  - `aarch64-linux-android`
  - `armv7-linux-androideabi`
  - `x86_64-linux-android`
  - `i686-linux-android`
- Document `CREMONA_CC=/path/to/<abi>-clang`.
- Add a minimal `examples/android-native/` project.

## Phase 1: native activity entry point

Goal: a Cremona program can define `ANativeActivity_onCreate` and receive an
`android_app`.

Implementation options:

1. Use an `unsafe rust { ... }` item containing:
   - `#[no_mangle] public extern "C" fn ANativeActivity_onCreate(...)`
   - calls into `ndk` / `android-activity`
2. Later, add first-class `extern fun` declarations to Cremona and generate
   C prototypes directly.

Deliverables:

- `stdlib/android.cremona` with:
  - `AndroidApp` handle
  - lifecycle callbacks
  - `ANativeWindow` access
  - asset manager access
- A minimal app that clears the screen or prints a log.

## Phase 2: NDK bindings

Goal: expose the NDK APIs needed by ordinary apps.

Modules:

- `android.window`: `ANativeWindow`, lock/unlock, format, buffers
- `android.input`: `AInputQueue`, `AInputEvent`, motion/key events
- `android.asset`: `AAssetManager`, `AAsset`
- `android.sensor`: `ASensorManager`, `ASensorEventQueue`
- `android.audio`: `AAudioStreamBuilder`, `AAudioStream`
- `android.log`: `__android_log_print`

Approach:

- Prefer Rust crates (`ndk`, `ndk-sys`, `android-activity`) through inline Rust
  initially.
- Add direct C bindings later via `extern fun`.

## Phase 3: graphics and UI

Goal: render with OpenGL ES or Vulkan.

Deliverables:

- `android.gl`: EGL context creation and swap buffers
- `android.vulkan`: surface creation through `VK_KHR_android_surface`
- optional `android.ui`: simple immediate-mode UI wrapper

## Phase 4: packaging and deployment

Goal: produce installable APK/AAB files.

Deliverables:

- `AndroidManifest.xml` template
- `aapt2` resource packaging
- `zipalign`
- `apksigner`
- debug keystore generation
- `adb install` / `adb logcat` helpers
- optional AAB support for Play Store

## Phase 5: standard library and tests

Goal: make Android support a normal part of Cremona.

Deliverables:

- `cremona test` fixtures for Android glue where host-testable
- documentation in `README.md`
- example apps:
  - hello native activity
  - OpenGL ES triangle
  - input + audio demo
- `cremona new android <name>` scaffold

## First concrete implementation

The first concrete deliverable should be a minimal native-activity sample that:

1. compiles Cremona + inline Rust to an Android `.so`;
2. packages it into an APK;
3. installs and runs on an emulator;
4. logs `Hello from Cremona` from `ANativeActivity_onCreate`.

That sample is the acceptance test for Phase 0 and Phase 1.
