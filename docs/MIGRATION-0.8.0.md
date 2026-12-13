# Migrating to Cremona 0.8.0: Unified `var` and `Read<T>` / `Write<T>` Permissions

> **Update (0.9.0):** the `func` keyword and the `->` return spelling
> were removed. Declarations are always `fun name(args): Ret`
> (with `Read<T>`/`Write<T>` permissions unchanged). The parser
> rejects `func`/`->` returns with E0005; `cremona fmt` no longer
> emits them. Examples below predate the removal - read `func` as
> `fun` and `) -> T` as `): T`.

Cremona `0.8.0` removes the legacy `val` keyword and replaces `val`/`var` with a unified `var` declaration keyword backed by compile-time permission qualifiers:

- `Read<T>`: Read-only binding (default in `mode imp`). Cannot be reassigned or mutably borrowed (`&mut`).
- `Write<T>`: Mutable binding. Can be reassigned, mutated in place, and mutably borrowed (`&mut`).

`Read<T>` and `Write<T>` are **compiler-level qualifiers**, not runtime wrapper types. They generate identical C/machine representations to `T` with zero runtime overhead and preserve all existing ownership and borrow-checking guarantees.

---

## Syntax Comparison

### Before (`0.7.0`)

```cremona
val name = "Kenneth"
var age = 20
global val PI: Float64 = 3.14;
global var COUNT: Int64 = 0;
```

### After (`0.8.0` - `mode imp`, default)

In `mode imp`, types and permissions are inferred, defaulting to `Read<T>`. Use `Write<T>` whenever mutation is intended:

```cremona
mode imp;

var name = "Kenneth"             // inferred Read<String>
var age: Write<Int32> = 20       // explicit Write<Int32>
global var PI: Float64 = 3.14;   // defaults to Read<Float64>
global var COUNT: Write<Int64> = 0;
```

### After (`0.8.0` - `mode exp`)

In `mode exp`, all `var` declarations, `global var` declarations, and non-reference function parameters must specify both an explicit type and an explicit `Read<T>` or `Write<T>` permission:

```cremona
mode exp;

fun increment(x: Write<Int32>, delta: Read<Int32>): Int32 {
    x = x + delta;
    return x;
}

fun main() {
    var name: Read<String> = "Kenneth";
    var age: Write<Int32> = 20;
    age = increment(age, 1);
    println(name, age);
}
```

---

## Quick Migration Checklist

1. Replace `val x = ...` with `var x = ...` (defaults to `Read<T>` in `mode imp`) or `var x: Read<T> = ...` (required in `mode exp`).
2. Replace `var x = ...` (when `x` is reassigned or `&mut x` borrowed) with `var x: Write<T> = ...`.
3. Replace `global val NAME: T = ...` with `global var NAME: T = ...` (or `Read<T>`), and `global var NAME: T = ...` (if mutated) with `global var NAME: Write<T> = ...`.
4. Note that `Read<T>` and `Write<T>` are binding/parameter qualifiers only; they cannot be nested inside `Vec<...>`, `Option<...>`, struct fields, or return types (`E0201`).
5. Reference permissions remain `&T` (shared) and `&mut T` (exclusive mutable):
   - `var r: Read<&mut T> = &mut x`: `r` cannot be rebound, while `*r = ...` mutates `x`.
   - `var r: Write<&T> = &x`: `r` can be rebound to another `&T`, while `*r = ...` is rejected.
