# Cremona Swift-Inspired Syntax Reference (`0.8.0`)

> **Update (0.9.0):** the `func` keyword and the `->` return spelling
> were removed. Declarations are always `fun name(args): Ret`
> (with `Read<T>`/`Write<T>` permissions unchanged). The parser
> rejects `func`/`->` returns with E0005; `cremona fmt` no longer
> emits them. Examples below predate the removal - read `func` as
> `fun` and `) -> T` as `): T`.

Cremona `0.8.0` adopts a readable, Swift-inspired syntax with descriptive keywords and minimal symbolic noise while preserving strict static typing, `Read<T>`/`Write<T>` permissions, and borrow checking.

## 1. Functions (`func` and `->`)

```cremona
func add(a: Int32, b: Int32) -> Int32 {
    return a + b
}

func greet(name: String) {
    println("Hello, " + name)
}
```

## 2. Variables and Permissions (`var`, `Read<T>`, `Write<T>`)

- **`mode imp` (default):** Infers types and defaults to `Read<T>`. Mutable bindings require `Write<T>`.
- **`mode exp`:** Requires both explicit types and `Read<T>` / `Write<T>` permissions.

```cremona
var name = "Kenneth"           // Read<String> in mode imp
var age: Write<Int32> = 20     // mutable Write<Int32>
```

## 3. Parenthesis-Free Control Flow & Ranges

- `if cond { ... } else { ... }`
- `while cond { ... }`
- `for i in 0..<10 { ... }` (half-open range) and `for i in 1...5 { ... }` (closed inclusive range)
- `for item in items { ... }`

## 4. Early Exit (`guard`)

```cremona
func unwrap_positive(opt: Option<Int32>) -> Int32 {
    guard let Some(v) = opt else {
        return 0
    }
    guard v > 0 else {
        return 0
    }
    return v
}
```

## 5. Pattern Matching (`switch` / `case` / `default`)

```cremona
var label = switch score {
    case 0: "none"
    case x where x >= 90 and x <= 100: "A"
    default: "other"
}
```

## 6. Descriptive Pointers, References & Operators

Cremona prioritizes descriptive non-symbolic syntax for pointers, references, borrowing, and dereferencing (with C/Rust-style `*` and `&` retained only as optional shorthand; `cremona fmt` rewrites to the primary forms):

- **Safe immutable reference:** `var r: Reference<Int32> = borrow(x)` (shorthand: `var r: &Int32 = &x`)
- **Safe mutable reference:** `var m: MutableReference<Int32> = borrow_mut(x)` (shorthand: `var m: &mut Int32 = &mut x`)
- **Raw pointer (distinct from safe references):** `var p: Pointer<Int32> = address(of: x)` (shorthand: `var p: *Int32 = &x`)
- **Dereferencing:** `p.value` / `p.value = 20` (shorthand: `*p` / `*p = 20`)
- **Boolean logic:** `and`, `or`, `not` (alongside `&&`, `||`, `!`).
- **Module & static type access:** dot notation (`import std.io.read_file`, `StringIndex.new()`, `Vec<Int32>.with_capacity(8)`).
