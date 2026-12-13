use std::path::{Path, PathBuf};
use std::process::Command;

use cremona_core::{codegen, pipeline};

const VERSION: &str = "0.9.0";

fn main() {
    let code = run(std::env::args().skip(1).collect());
    std::process::exit(code);
}

fn run(args: Vec<String>) -> i32 {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" || args[0] == "help" {
        print_help();
        return 0;
    }
    if args[0] == "--version" || args[0] == "-V" {
        println!("cremona {}", VERSION);
        return 0;
    }
    // `--offline` is a driver flag only before the script `--`
    // separator (after it, it belongs to the script).
    let dash = args.iter().position(|a| a == "--").unwrap_or(args.len());
    if args[..dash].contains(&"--offline".to_string()) {
        std::env::set_var("CREMONA_OFFLINE", "1");
    }
    let hermetic = args[..dash].contains(&"--hermetic".to_string());
    if hermetic {
        std::env::set_var("CREMONA_HERMETIC", "1");
    }
    if args[..dash].contains(&"--deny-unsafe".to_string()) {
        std::env::set_var("CREMONA_DENY_UNSAFE", "1");
    }
    if args[..dash].contains(&"--allow-stdlib-shadow".to_string()) {
        std::env::set_var("CREMONA_ALLOW_STDLIB_SHADOW", "1");
    }
    if args[..dash].contains(&"--all-features".to_string()) {
        std::env::set_var("CREMONA_FEATURES", "*");
    } else if let Some(v) = test_flag(&args, "--features") {
        // test_flag scans pre-`--` pairs; reuse it for the value form.
        let dash = args.iter().position(|a| a == "--").unwrap_or(args.len());
        let ok = args[..dash].windows(2).any(|w| w[0] == "--features");
        if ok {
            std::env::set_var("CREMONA_FEATURES", v);
        }
    }
    // `--export <fun>` (repeatable, or `--export=<fun>`): emit a stable
    // `cremona_export_<fun>` C wrapper per named kernel (codegen reads
    // CREMONA_EXPORTS, like CREMONA_TARGET). Stripped like other
    // driver flags so it never reaches the script or path parsing.
    {
        let mut names: Vec<String> = vec![];
        let mut i = 0;
        while i < dash {
            if args[i] == "--export" && i + 1 < dash {
                names.push(args[i + 1].clone());
                i += 2;
            } else if let Some(v) = args[i].strip_prefix("--export=") {
                names.push(v.to_string());
                i += 1;
            } else {
                i += 1;
            }
        }
        if !names.is_empty() {
            std::env::set_var("CREMONA_EXPORTS", names.join(","));
        }
    }
    let args: Vec<String> = {
        let mut kept: Vec<String> = vec![];
        let mut skip_next = false;
        for (i, a) in args.into_iter().enumerate() {
            if i >= dash {
                kept.push(a);
            } else if skip_next {
                skip_next = false;
            } else if a == "--export" {
                skip_next = true;
            } else if a.starts_with("--export=") {
                // dropped with its value inline
            } else if a != "--offline" && a != "--allow-stdlib-shadow" {
                kept.push(a);
            }
        }
        kept
    };
    let args = match apply_target(&args) {
        Ok(a) => a,
        Err(c) => return c,
    };
    match args[0].as_str() {
        "check" => cmd_check(get_path(&args)),
        "lint" => cmd_lint(get_path(&args), args.iter().any(|a| a == "--json")),
        "doc" => cmd_doc(get_path(&args)),
        "unsafe-audit" => cmd_unsafe_audit(get_path(&args), args.iter().any(|a| a == "--json")),
        "explain" => cmd_explain(args.get(1).map(|s| s.as_str())),
        "build" => cmd_build(
            get_path(&args),
            default_exe(get_path(&args)),
            args.iter().any(|a| a == "--frozen"),
            &args,
        ),
        "run" => {
            if args.iter().any(|a| a == "--watch") {
                let f = args[1..]
                    .iter()
                    .find(|a| *a != "--watch")
                    .map(|s| s.as_str())
                    .unwrap_or("");
                if f.is_empty() {
                    eprintln!("error: missing <file>");
                    return 2;
                }
                cmd_watch(f)
            } else {
                let frozen = args[2..].iter().any(|a| a == "--frozen");
                let prof = cli_profile(&args).is_some();
                let mut clean: Vec<String> = vec![args[0].clone(), args[1].clone()];
                let mut skip = false;
                for a in &args[2..] {
                    if skip {
                        skip = false;
                        continue;
                    }
                    if (prof && a == "--profile") || a == "--features" {
                        skip = true;
                        continue;
                    }
                    if a != "--frozen"
                        && a != "--all-features"
                        && a != "--hermetic"
                        && a != "--allow-stdlib-shadow"
                    {
                        clean.push(a.clone());
                    }
                }
                cmd_run(get_path(&clean), script_argv(&clean), frozen, &args)
            }
        }
        "fmt" => cmd_fmt(get_path(&args)),
        "fix" => cmd_fix(get_path(&args), true),
        "tree" => cmd_tree(get_path(&args)),
        "metadata" => cmd_metadata(get_path(&args)),
        "verify" => cmd_verify(get_path(&args)),
        "package" => cmd_package(get_path(&args)),
        "install" => cmd_install(get_path(&args)),
        "vendor" => cmd_vendor(get_path(&args)),
        "update" => cmd_update(get_path(&args)),
        "test" => {
            if args.iter().any(|a| a == "--doc") {
                let dir = args.get(1).filter(|s| *s != "--doc").map(|s| s.as_str());
                cmd_test_doc(dir)
            } else {
                cmd_test(&args)
            }
        }
        "new" => cmd_new(args.get(1).map(|s| s.as_str())),
        "repl" => cmd_repl(),
        "-e" => cmd_eval(args.get(1).map(|s| s.as_str())),
        _ => {
            eprintln!("error: unknown command `{}`", args[0]);
            eprintln!("run `cremona --help` for usage");
            2
        }
    }
}

fn get_path(args: &[String]) -> &str {
    // First non-flag argument before any script `--` separator (flag
    // pairs like `--profile dev` are skipped, never mistaken for paths).
    let dash = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let mut i = 1;
    while i < dash {
        match args[i].as_str() {
            "--profile" | "--target" | "--jobs" | "--bench-max-ms" | "--features" => i += 1,
            s if s == "--frozen"
                || s == "--offline"
                || s == "--hermetic"
                || s == "--allow-stdlib-shadow"
                || s == "--watch"
                || s == "--bench"
                || s == "--all-features"
                || s == "--doc" => {}
            s if !s.starts_with('-') => return &args[i],
            _ => {}
        }
        i += 1;
    }
    eprintln!("error: missing <file>");
    eprintln!("run `cremona --help` for usage");
    std::process::exit(2);
}

fn print_help() {
    println!("cremona {} - Cremona language compiler (Core MVP)", VERSION);
    println!();
    println!("USAGE:");
    println!("    cremona check <file>        parse and analyse without linking");
    println!("    cremona lint <file> [--json]  run static lint checks (unused/shadow/unreachable)");
    println!("    cremona doc <file>            generate Markdown API docs for pub items");
    println!("    cremona build <file>        compile and link an executable");
    println!("    cremona build <file> --frozen  verify against cremona.lock");
    println!("    cremona run <file>          compile, link and execute");
    println!("    cremona run <file> --frozen   frozen verify, then run");
    println!("    (.cremona, .vv and .vvt sources are equivalent)");
    println!("    cremona run <file> -- args    run with script arguments in `args`");
    println!("    cremona test [dir]            run the Cremona fixture test suite");
    println!("    cremona test --doc            run README fences plus examples");
    println!("    cremona new <name>            scaffold a new single-dir project");
    println!("    cremona run --watch <file>    re-run on file change");
    println!("    cremona fmt <file>            normalize whitespace and trailing newline");
    println!("    cremona unsafe-audit <file> [--json]  list unsafe sites + safety clauses");
    println!("    cremona explain <code>       explain a diagnostic code (e.g. E0302)");
    println!("    --deny-unsafe                reject any unsafe construct (E0012)");
    println!("    cremona fix <file>            auto-apply machine-applicable lints");
    println!("    cremona tree <file>           show the import dependency tree");
    println!("    cremona metadata <file>      print crate metadata as JSON");
    println!("    cremona verify <file>         recompute lock and cache digests");
    println!("    cremona package <file>        zip entry tree plus manifest and lock");
    println!("    cremona install <file>        build and copy the binary to ~/.local/bin");
    println!("    cremona vendor <file>         copy manifest deps under vendor/");
    println!("    cremona update <file>         refresh cremona.lock against bounds");
    println!("    --offline                      no network; use caches or fail");
    println!("    --profile dev|release        C opt level (manifest [profile] default)");
    println!("    --target <triple>            use <triple>-gcc as the C driver");
    println!("    --jobs N                     fixture threads (test)");
    println!("    run --hermetic               strict entry; deny subprocess, env, file I/O, cwd");
    println!("    --allow-stdlib-shadow        opt in to a local `std/` shadowing the stdlib");
    println!("    --features a,b / --all-features  enable manifest features");
    println!("    --export <fun>               emit cremona_export_<fun> wrapper (repeatable)");
    println!("    --bench [--bench-max-ms N]   time fixture exes, bound them");
    println!("    cremona repl                  interactive session (definitions persist)");
    println!("    cremona -e 'expr'              evaluate a scriptlet and print its value");
    println!("    cremona --version             display version");
    println!("    cremona --help                show this help");
    println!();
    println!("EXIT CODES: 0 success, 1 compilation failure, 2 usage error.");
    println!("`run` exits with the compiled program's status on success.");
}

/// `cremona explain <code>`: short, actionable description of a diagnostic.
fn cmd_explain(code: Option<&str>) -> i32 {
    let code = match code {
        Some(c) => c.trim().to_ascii_uppercase(),
        None => {
            eprintln!("error: missing <code>");
            eprintln!("e.g. `cremona explain E0302`");
            return 2;
        }
    };
    let text = match code.as_str() {
        "E0011" => "`unsafe` requires a `safety \"...\"` clause explaining why it is sound.\nAdd one, or remove the unsafe construct in favour of a safe API.",
        "E0012" => "`--deny-unsafe` (or CREMONA_DENY_UNSAFE) rejected an unsafe construct.\nMove the unsafe code behind a typed standard-library seam.",
        "E0201" => "Type mismatch: the value's type does not match what the operation expects.\nCheck the annotation, argument types, and numeric widths.",
        "E0205" => "Assignment or mutable borrow of a read-only (`Read<T>`) binding or shared (`&`) reference.\nDeclare the binding with `Write<T>` (e.g. `var x: Write<T> = ...`) or use `&mut`.",
        "E0301" => "Use of a moved or borrowed value.\nOwned values move on assignment/return; re-borrow (`&x`) or clone before reuse.",
        "E0302" => "Conflicting borrows: a place is used while a live borrow overlaps it.\nFor two mutable Vec element borrows use `v.swap(i, j)` or `v.set2(i, j, a, b)` instead of `&mut v[i]` twice.",
        "E0303" => "Cannot borrow this expression: only place expressions (variables, fields, derefs, indices) have addresses.\nBind the value to a local first.",
        "E0401" => "Unknown name, field, method, or associated function.\nCheck spelling and that the item is `pub` and imported.",
        "E0701" => "Module/import resolution failed (missing module, path, or non-empty imports in single-file mode).\nCompile the entry file so imports resolve on disk.",
        "W1006" => "Numeric literal suffixes (`1i64`) are deprecated.\nUse an `Int64`/`Float64` annotation or context instead.",
        "W1007" => "Bare `unsafe` without a `safety` clause.\nAdd `safety \"...\"`; `mode exp` promotes this to E0011.",
        "I0001" => "Non-SI unit used (compiles fine).\nConsider the SI equivalent named in the hint; see `std.units` for the SI/non-SI classification.",
        _ => {
            eprintln!("error: unknown diagnostic code `{}`", code);
            eprintln!("try one of: E0011 E0012 E0201 E0205 E0301 E0302 E0303 E0401 E0701 W1006 W1007 I0001");
            return 2;
        }
    };
    println!("{}: {}", code, text);
    0
}

/// Print non-fatal warnings (if any) to stderr; compilation succeeded.
fn emit_warnings(checked: &cremona_core::sema::Checked) {
    use cremona_core::source::Source;
    let fallback = Source::new("<unknown>".to_string(), String::new());
    for w in &checked.warnings {
        let src = w
            .file
            .as_ref()
            .and_then(|f| checked.files.iter().find(|s| &s.name == f))
            .unwrap_or(checked.files.first().unwrap_or(&fallback));
        eprintln!("{}", w.render(src));
    }
}

fn cmd_check(path: &str) -> i32 {
    match pipeline::front_end_file(Path::new(path)) {
        Ok(checked) => {
            emit_warnings(&checked);
            println!("ok: {} is well-formed", path);
            0
        }
        Err(fd) => {
            eprintln!("{}", fd.render());
            1
        }
    }
}

/// `cremona lint <file> [--json]`: run static lint checks (luacheck-style).
fn cmd_lint(path: &str, json: bool) -> i32 {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: cannot read `{}`: {}", path, e);
            return 2;
        }
    };
    let src = cremona_core::source::Source::new(path.to_string(), text);
    let prog = match pipeline::parse_unit(&src) {
        Ok(p) => p,
        Err(ds) => {
            for d in &ds {
                eprintln!("{}", d.render(&src));
            }
            return 1;
        }
    };
    let warnings = cremona_core::lint::lint_program(&prog);
    if json {
        let mut rows = Vec::new();
        for w in &warnings {
            let (line, col) = src.line_col(w.span.start);
            rows.push(format!(
                "{{\"code\":\"{}\",\"line\":{},\"col\":{},\"message\":\"{}\"}}",
                w.code,
                line,
                col,
                w.message.replace('"', "\\\"")
            ));
        }
        println!("[{}]", rows.join(","));
    } else if warnings.is_empty() {
        println!("ok: {} has no lint warnings", path);
    } else {
        for w in &warnings {
            let (line, col) = src.line_col(w.span.start);
            eprintln!("lint[{}]: {} --> {}:{}:{}", w.code, w.message, path, line, col);
        }
    }
    if warnings.is_empty() { 0 } else { 1 }
}

/// `cremona doc <file>`: generate Markdown API docs from `pub` items & leading `//` comments.
fn cmd_doc(path: &str) -> i32 {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: cannot read `{}`: {}", path, e);
            return 2;
        }
    };
    let src = cremona_core::source::Source::new(path.to_string(), text.clone());
    let prog = match pipeline::parse_unit(&src) {
        Ok(p) => p,
        Err(ds) => {
            for d in &ds {
                eprintln!("{}", d.render(&src));
            }
            return 1;
        }
    };
    let lines: Vec<&str> = text.lines().collect();
    let leading_doc = |byte_pos: usize| -> String {
        let (ln, _) = src.line_col(byte_pos);
        if ln <= 1 {
            return String::new();
        }
        let mut idx = ln - 2;
        let mut docs = Vec::new();
        loop {
            let t = lines.get(idx).map(|s| s.trim()).unwrap_or("");
            if let Some(rest) = t.strip_prefix("//") {
                docs.push(rest.trim());
                if idx == 0 {
                    break;
                }
                idx -= 1;
            } else {
                break;
            }
        }
        docs.reverse();
        docs.join(" ")
    };

    let mod_name = prog.module.as_deref().unwrap_or(path);
    println!("# Module `{}`\n", mod_name);
    for s in &prog.structs {
        if !s.is_pub {
            continue;
        }
        println!("## `struct {}`", s.name);
        let d = leading_doc(s.span.start);
        if !d.is_empty() {
            println!("\n{}", d);
        }
        println!();
    }
    for e in &prog.enums {
        if !e.is_pub {
            continue;
        }
        println!("## `enum {}`", e.name);
        let d = leading_doc(e.span.start);
        if !d.is_empty() {
            println!("\n{}", d);
        }
        println!();
    }
    for f in &prog.funs {
        if !f.is_pub {
            continue;
        }
        let params: Vec<String> = f
            .params
            .iter()
            .map(|p| format!("{}: {}", p.name, p.ty.display()))
            .collect();
        println!("### `fun {}({}): {}`", f.name, params.join(", "), f.ret.display());
        let d = leading_doc(f.span.start);
        if !d.is_empty() {
            println!("\n{}", d);
        }
        println!();
    }
    0
}

/// `cremona unsafe-audit <file> [--json]`: list every `unsafe` construct and
/// its `safety` clause. Exit 1 if any site is undocumented.
fn cmd_unsafe_audit(path: &str, json: bool) -> i32 {
    match pipeline::front_end_file(Path::new(path)) {
        Ok(checked) => {
            let sites = &checked.unsafe_sites;
            let src = checked.files.first();
            let mut undocumented = 0usize;
            if json {
                let mut rows = Vec::new();
                for s in sites {
                    let (line, col) = src
                        .map(|x| x.line_col(s.span.start))
                        .unwrap_or((0, 0));
                    if !s.documented() {
                        undocumented += 1;
                    }
                    rows.push(format!(
                        "{{\"kind\":\"{}\",\"line\":{},\"col\":{},\"documented\":{},\"safety\":{}}}",
                        s.kind.as_str(),
                        line,
                        col,
                        s.documented(),
                        match &s.safety {
                            Some(t) => format!("\"{}\"", t.replace('"', "\\\"")),
                            None => "null".to_string(),
                        }
                    ));
                }
                println!("[{}]", rows.join(","));
            } else {
                for s in sites {
                    let (line, col) = src
                        .map(|x| x.line_col(s.span.start))
                        .unwrap_or((0, 0));
                    if !s.documented() {
                        undocumented += 1;
                    }
                    match &s.safety {
                        Some(t) => println!(
                            "{}:{}:{} {} (safety: \"{}\")",
                            path,
                            line,
                            col,
                            s.kind.as_str(),
                            t
                        ),
                        None => println!(
                            "{}:{}:{} {} (MISSING safety clause)",
                            path,
                            line,
                            col,
                            s.kind.as_str()
                        ),
                    }
                }
                println!("{} unsafe site(s), {} undocumented", sites.len(), undocumented);
            }
            if undocumented > 0 { 1 } else { 0 }
        }
        Err(fd) => {
            eprintln!("{}", fd.render());
            1
        }
    }
}

/// Scaffold a minimal single-dir project (`cremona.toml`-less in 0.1.0: the
/// project root is the entry file's directory; `import a::b::x` loads
/// `<root>/a/b.cremona` declaring `module a.b;`).
fn cmd_new(name: Option<&str>) -> i32 {
    let name = match name {
        Some(n) => n,
        None => {
            eprintln!("error: missing <name> (`cremona new <name>`)");
            return 2;
        }
    };
    let dir = Path::new(name);
    if dir.exists() {
        eprintln!("error: `{}` already exists", name);
        return 1;
    }
    if let Err(e) = std::fs::create_dir_all(dir) {
        eprintln!("error: cannot create `{}`: {}", name, e);
        return 1;
    }
    let main = dir.join("main.cremona");
    let template = "mode exp;
fun main() {
    var answer: Read<Int32> = 42
    println(answer)
}
";
    if let Err(e) = std::fs::write(&main, template) {
        eprintln!("error: cannot write `{}`: {}", main.display(), e);
        return 1;
    }
    println!("created {} (entry: {})", name, main.display());
    println!("hint: add `util.cremona` with `module util;` + `import util::help;` for multi-file");
    0
}

fn target_dir() -> PathBuf {
    PathBuf::from("target/cremona")
}

fn default_exe(path: &str) -> PathBuf {
    let stem = Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("a");
    target_dir().join(stem)
}

/// Front-end + C lowering + cc link. Returns exe path or prints diags.
/// File-based: `path` is the entry file; its imports resolve from its directory.
/// Successful builds cache by content hash (version + toolchain + sources);
/// a cache hit skips C emission and linking entirely.
/// One fixture outcome: worker index, display name, pass, output lines,
/// optional bench median.
type FixtureRow = (usize, String, bool, Vec<String>, Option<u128>);

/// Build options (bundled: clippy arity limit).
#[derive(Clone)]
struct BuildOpts {
    quiet: bool,
    frozen: bool,
    profile: String,
    lto: bool,
}

/// `--profile <name>` before the script `--` separator, if present.
fn cli_profile(args: &[String]) -> Option<String> {
    let dash = args.iter().position(|a| a == "--").unwrap_or(args.len());
    args[..dash]
        .windows(2)
        .find(|w| w[0] == "--profile")
        .map(|w| w[1].clone())
}

/// Profile plus LTO from CLI, else the entry manifest, else release.
fn opts_for(entry: &str, args: &[String], quiet: bool, frozen: bool) -> BuildOpts {
    let root = Path::new(entry)
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let (mut profile, mut lto) = (None, false);
    if let Ok(text) = std::fs::read_to_string(root.join("cremona.toml")) {
        if let Ok(m) = cremona_core::manifest::parse(&text) {
            profile = m.profile_default;
            lto = m.profile_lto;
        }
    }
    let profile = cli_profile(args)
        .or(profile)
        .unwrap_or_else(|| "release".to_string());
    BuildOpts {
        quiet,
        frozen,
        profile: profile.clone(),
        lto: lto && profile == "release",
    }
}

/// A target triple is a driver-name component, never a shell fragment:
/// ASCII letters, digits, `-`, `_`, `.`, and `+`, starting alphanumeric.
fn valid_target_triple(triple: &str) -> bool {
    !triple.is_empty()
        && triple.len() <= 128
        && triple
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && triple
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+'))
}

/// Resolve a wasi-sdk clang for `--target wasm32-wasi*`: returns the
/// full `CREMONA_CC` value (program + `--sysroot`/`--target` args).
/// Searches `$CREMONA_WASI_CLANG`, `/opt/wasi-sdk/bin/clang`,
/// `~/wasi-sdk/bin/clang`, then PATH `clang` / `wasm32-wasi-clang`.
fn wasip2_target() -> bool {
    std::env::var("CREMONA_TARGET").is_ok_and(|t| t == "wasm32-wasip2")
}

fn wasithreads_target() -> bool {
    std::env::var("CREMONA_TARGET").is_ok_and(|t| t == "wasm32-wasip1-threads")
}

fn resolve_wasi_cc(triple: &str) -> Option<String> {
    let mut candidates: Vec<std::path::PathBuf> = vec![];
    if let Ok(p) = std::env::var("CREMONA_WASI_CLANG") {
        candidates.push(std::path::PathBuf::from(p));
    }
    candidates.push(std::path::PathBuf::from("/opt/wasi-sdk/bin/clang"));
    if let Ok(home) = std::env::var("HOME") {
        candidates.push(std::path::Path::new(&home).join("wasi-sdk/bin/clang"));
    }
    let mut clang: Option<std::path::PathBuf> = None;
    for c in &candidates {
        if c.exists() {
            clang = Some(c.clone());
            break;
        }
    }
    if clang.is_none() {
        clang = codegen::find_program("clang")
            .or_else(|| codegen::find_program("wasm32-wasi-clang"));
    }
    let clang = clang?;
    let mut out = clang.to_string_lossy().to_string();
    let sysroot = std::env::var("CREMONA_WASI_SYSROOT").ok().filter(|v| !v.is_empty()).or_else(|| {
        clang
            .parent()
            .and_then(|bin| bin.parent())
            .map(|root| root.join("share/wasi-sysroot"))
            .filter(|p| p.exists())
            .map(|p| p.to_string_lossy().to_string())
    });
    if let Some(sr) = sysroot {
        out.push_str(&format!(" --sysroot={}", sr));
    }
    out.push_str(match triple {
        "wasm32-wasip2" => " --target=wasm32-wasip2",
        "wasm32-wasip1-threads" => " --target=wasm32-wasip1-threads -pthread -Wl,--import-memory -Wl,--shared-memory -Wl,--export-memory -Wl,--initial-memory=67108864 -Wl,--max-memory=67108864",
        _ => " --target=wasm32-wasip1",
    });
    Some(out)
}

fn wasm_target() -> bool {
    std::env::var("CREMONA_TARGET").is_ok_and(|t| t.starts_with("wasm32"))
}

/// `--target <triple>` resolves `<triple>-gcc` on PATH into CREMONA_CC.
/// No shell is involved; the triple is validated before it becomes a
/// program name, and `find_program` searches PATH directly.
fn apply_target(args: &[String]) -> Result<Vec<String>, i32> {
    let dash = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let pos = args[..dash].iter().position(|a| *a == "--target");
    let Some(p) = pos else {
        return Ok(args.to_vec());
    };
    let triple = args.get(p + 1).map(|s| s.as_str()).unwrap_or("");
    if triple.is_empty() {
        eprintln!("error: --target needs a triple");
        return Err(2);
    }
    // WebAssembly (WASI preview1): resolve a wasi-sdk clang instead of
    // the host `<triple>-gcc` driver convention.
    if matches!(
        triple,
        "wasm32-wasi" | "wasm32-wasip1" | "wasm32-wasip2" | "wasm32-wasip1-threads"
    ) {
        let Some(cc_value) = resolve_wasi_cc(triple) else {
            eprintln!(
                "error: no WASI clang found (install wasi-sdk, or set CREMONA_WASI_CLANG); wasm32-unknown-unknown has no libc headers - use wasm32-wasi"
            );
            return Err(2);
        };
        std::env::set_var("CREMONA_CC", &cc_value);
        std::env::set_var(
            "CREMONA_TARGET",
            match triple {
                "wasm32-wasip2" => "wasm32-wasip2",
                "wasm32-wasip1-threads" => "wasm32-wasip1-threads",
                _ => "wasm32-wasi",
            },
        );
        let mut out = args.to_vec();
        out.drain(p..p + 2);
        return Ok(out);
    }
    if triple == "wasm32-unknown-unknown" {
        eprintln!("error: wasm32-unknown-unknown has no libc headers; use --target wasm32-wasi");
        return Err(2);
    }
    if !valid_target_triple(triple) {
        eprintln!("error: invalid target triple `{}`", triple);
        return Err(2);
    }
    let driver = format!("{}-gcc", triple);
    let Some(found) = codegen::find_program(&driver) else {
        eprintln!(
            "error: no driver `{}` on PATH (host toolchains only)",
            driver
        );
        return Err(2);
    };
    std::env::set_var("CREMONA_CC", &found);
    let mut out = args.to_vec();
    out.drain(p..p + 2);
    Ok(out)
}


/// `--export` names from CREMONA_EXPORTS (set by the CLI flag).
fn component_exports() -> Vec<String> {
    std::env::var("CREMONA_EXPORTS")
        .map(|v| {
            v.split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// WIT scalar type for a Cremona type (component exports are
/// scalar-only; String/Vec/struct kernels need hand-written glue).
fn wit_scalar(ty: &cremona_core::ast::Ty) -> Option<&'static str> {
    use cremona_core::ast::Ty;
    Some(match ty {
        Ty::Int32 => "s32",
        Ty::Int64 => "s64",
        Ty::Float64 => "f64",
        Ty::Bool => "bool",
        _ => return None,
    })
}

fn c_scalar(ty: &cremona_core::ast::Ty) -> Option<&'static str> {
    use cremona_core::ast::Ty;
    Some(match ty {
        Ty::Int32 => "int32_t",
        Ty::Int64 => "int64_t",
        Ty::Float64 => "double",
        Ty::Bool => "int",
        Ty::Unit => "void",
        _ => return None,
    })
}

/// Component build (S15 integrated): synthesize a WIT world from the
/// `--export`ed kernels, generate wit-bindgen C glue delegating to
/// the `cremona_export_<fun>` wrappers, and link a wasip2 component
/// with the WASI clang. World is always `cremona:kernel/kernel`.
fn build_component(
    c_file: &Path,
    exe: &Path,
    stem: &str,
    opts: &BuildOpts,
    checked: &cremona_core::sema::Checked,
    extras: &[cremona_core::foreign::LinkExtra],
) -> Result<(), String> {
    use cremona_core::ast::Ty;
    let wit_bindgen = std::env::var_os("CREMONA_WIT_BINDGEN")
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .or_else(|| codegen::find_program("wit-bindgen"))
        .ok_or_else(|| {
            "wit-bindgen not found (install it, or set CREMONA_WIT_BINDGEN); \
             component export needs the wit-bindgen C generator"
                .to_string()
        })?;
    // Resolve exports to declarations (bare or qualified), in flag order.
    let mut funs: Vec<&cremona_core::ast::FunDecl> = vec![];
    for name in component_exports() {
        let f = checked
            .program
            .funs
            .iter()
            .find(|f| {
                f.name == name
                    || cremona_core::resolver::qname(&f.module, &f.name) == name
            })
            .ok_or_else(|| format!("--export `{}` matches no function", name))?;
        if funs.iter().any(|g| g.name == f.name) {
            return Err(format!(
                "duplicate export name `{}` (exports are by bare fun name)",
                f.name
            ));
        }
        funs.push(f);
    }
    let mut wit = String::from("package cremona:kernel;\nworld kernel {\n");
    let mut impl_c = String::from("#include \"kernel.h\"\n#include <stdbool.h>\n");
    for f in &funs {
        let kebab = f.name.replace('_', "-");
        let mut params = vec![];
        let mut c_params = vec![];
        let mut w_params = vec![];
        for prm in &f.params {
            let wt = wit_scalar(&prm.ty).ok_or_else(|| {
                format!(
                    "exported kernel `{}` param `{}` is not a component scalar \
                     (String/Vec/struct exports need hand-written glue)",
                    f.name, prm.name
                )
            })?;
            let ct = c_scalar(&prm.ty).expect("scalar");
            params.push(prm.name.clone());
            c_params.push(format!("{} {}", ct, prm.name));
            w_params.push(format!("{}: {}", prm.name, wt));
        }
        let (ret_wit, ret_c) = if f.ret == Ty::Unit {
            (String::new(), "void")
        } else {
            let wt = wit_scalar(&f.ret).ok_or_else(|| {
                format!(
                    "exported kernel `{}` return is not a component scalar \
                     (String/Vec/struct exports need hand-written glue)",
                    f.name
                )
            })?;
            (format!(" -> {}", wt), c_scalar(&f.ret).expect("scalar"))
        };
        wit.push_str(&format!(
            "    export {}: func({}){};\n",
            kebab,
            w_params.join(", "),
            ret_wit
        ));
        let args = params.join(", ");
        let c_fn = format!("cremona_export_{}", f.name);
        // Cremona-side declaration (types only; names are irrelevant).
        let decl_params = if c_params.is_empty() {
            "void".to_string()
        } else {
            c_params
                .iter()
                .map(|x| x.rsplit_once(' ').map(|(t, _)| t.to_string()).unwrap_or_else(|| x.clone()))
                .collect::<Vec<_>>()
                .join(", ")
        };
        impl_c.push_str(&format!("{} {}({});\n", ret_c, c_fn, decl_params));
        let wit_ret_c = if f.ret == Ty::Unit {
            "void".to_string()
        } else if f.ret == Ty::Bool {
            "bool".to_string()
        } else {
            ret_c.to_string()
        };
        let wit_params = if c_params.is_empty() {
            "void".to_string()
        } else {
            c_params
                .iter()
                .map(|x| {
                    let (t, n) = x.rsplit_once(' ').unwrap();
                    if t == "int" {
                        format!("bool {}", n)
                    } else {
                        x.clone()
                    }
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        let export_fn = format!("exports_kernel_{}", f.name.replace('-', "_"));
        if f.ret == Ty::Unit {
            impl_c.push_str(&format!(
                "void {}({}) {{ {}({}); }}\n",
                export_fn, wit_params, c_fn, args
            ));
        } else if f.ret == Ty::Bool {
            impl_c.push_str(&format!(
                "{} {}({}) {{ return {}({}) != 0; }}\n",
                wit_ret_c, export_fn, wit_params, c_fn, args
            ));
        } else {
            impl_c.push_str(&format!(
                "{} {}({}) {{ return {}({}); }}\n",
                wit_ret_c, export_fn, wit_params, c_fn, args
            ));
        }
    }
    wit.push_str("}\n");
    let dir = exe.parent().unwrap_or_else(|| Path::new("."));
    let gen = dir.join(format!("{}_wit", stem));
    std::fs::create_dir_all(&gen).map_err(|e| format!("cannot create {}: {}", gen.display(), e))?;
    let wit_path = gen.join("kernel.wit");
    std::fs::write(&wit_path, &wit).map_err(|e| format!("cannot write {}: {}", wit_path.display(), e))?;
    let out = Command::new(&wit_bindgen)
        .arg("c")
        .arg("--out-dir")
        .arg(&gen)
        .arg(&wit_path)
        .output()
        .map_err(|e| format!("cannot run wit-bindgen: {}", e))?;
    if !out.status.success() {
        return Err(format!(
            "wit-bindgen failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let impl_path = gen.join("impl.c");
    std::fs::write(&impl_path, &impl_c)
        .map_err(|e| format!("cannot write {}: {}", impl_path.display(), e))?;
    // Link with the same WASI clang + prefix args as a normal build.
    let cc_env = std::env::var("CREMONA_CC").unwrap_or_default();
    let mut cc_tokens = cc_env.split_whitespace();
    let cc_prog = cc_tokens.next().unwrap_or("");
    let cc = if Path::new(cc_prog).exists() {
        PathBuf::from(cc_prog)
    } else {
        codegen::find_program(cc_prog)
            .or_else(codegen::find_cc)
            .ok_or_else(|| "no C compiler found (set CREMONA_CC)".to_string())?
    };
    let mut cmd = Command::new(&cc);
    cmd.args(cc_tokens);
    cmd.args(codegen::cc_flags(&opts.profile, opts.lto))
        .arg(format!("-I{}", gen.display()))
        .arg(&impl_path)
        .arg(gen.join("kernel.c"))
        .arg(c_file)
        .arg(gen.join("kernel_component_type.o"))
        .arg("-o")
        .arg(exe);
    for ex in extras {
        for a in &ex.archives {
            cmd.arg(a);
        }
        for a in &ex.link_args {
            cmd.arg(a);
        }
    }
    let out = cmd.output().map_err(|e| format!("cannot run {}: {}", cc.display(), e))?;
    if !out.status.success() {
        return Err(format!(
            "component link failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

fn build_exe(path: &str, opts: &BuildOpts) -> Result<PathBuf, i32> {
    let quiet = opts.quiet;
    let frozen = opts.frozen;
    let checked = pipeline::front_end_file(Path::new(path)).map_err(|fd| {
        if !quiet {
            eprintln!("{}", fd.render());
        }
        1
    })?;
    if let Ok(list) = std::env::var("CREMONA_EXPORTS") {
        for name in list.split(',').map(|x| x.trim()).filter(|x| !x.is_empty()) {
            let known = checked.program.funs.iter().any(|f| {
                f.name == name
                    || cremona_core::resolver::qname(&f.module, &f.name) == name
            });
            if !known {
                eprintln!("error: --export `{}` matches no function in this program", name);
                return Err(2);
            }
        }
    }
    if !quiet {
        emit_warnings(&checked);
        // Reproducibility lock (Batch 4): sources plus toolchain, beside
        // the entry. Quiet builds (REPL sessions, `-e`) skip it; the test
        // harness never reaches here (it calls the front end directly).
        if frozen {
            if let Err(e) = check_lock(path, &checked) {
                eprintln!("error: frozen lock mismatch: {}", e);
                return Err(2);
            }
        } else if let Err(e) = write_lock(path, &checked) {
            eprintln!("error: cannot write lock: {}", e);
            return Err(1);
        }
    }
    let stem = Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("a");
    let dir = target_dir();
    let exe = if wasm_target() {
        dir.join(format!("{}.wasm", stem))
    } else {
        dir.join(stem)
    };
    let digest = exe_digest(path, &checked);
    let sidecar = sidecar_for(path, &dir, stem);
    // Sidecar holds the exe digest plus the lowered-C digest (early
    // cutoff, à la carte: identical C skips the link even when inputs
    // moved, e.g. comment-only edits or compiler rebuilds).
    let cached: Vec<String> = std::fs::read_to_string(&sidecar)
        .ok()
        .map(|s| s.lines().map(|l| l.trim().to_string()).collect())
        .unwrap_or_default();
    if exe.exists() && cached.first().is_some_and(|d| *d == digest) {
        return Ok(exe);
    }
    let bundle = codegen::lower_bundle(&checked).map_err(|ice| {
        if !quiet {
            eprintln!("error[ICE]: internal compiler error: {}", ice.0);
        }
        1
    })?;
    let mut c_hash_buf = Vec::new();
    c_hash_buf.extend_from_slice(bundle.c_source.as_bytes());
    c_hash_buf.push(0);
    if let Some(rs) = &bundle.rust_source {
        c_hash_buf.extend_from_slice(rs.as_bytes());
    }
    c_hash_buf.push(0);
    if let Some(kt) = &bundle.kotlin_source {
        c_hash_buf.extend_from_slice(kt.as_bytes());
    }
    // The C hash must also cover the toolchain/target: identical C
    // linked by a different driver (e.g. wasi clang) is a different exe.
    c_hash_buf.push(0);
    c_hash_buf.extend_from_slice(
        std::env::var("CREMONA_CC").unwrap_or_default().as_bytes(),
    );
    c_hash_buf.push(0);
    c_hash_buf.extend_from_slice(
        std::env::var("CREMONA_TARGET").unwrap_or_default().as_bytes(),
    );
    let c_hex = cremona_core::sha256::hex(&c_hash_buf);
    if exe.exists() && cached.get(1).is_some_and(|c| *c == c_hex) {
        if !quiet {
            // This is a compiler note, not program output: keep stdout clean
            // for `cremona run` pipelines and numeric oracles.
            eprintln!("note: unchanged lowering; skipping link");
        }
        let _ = std::fs::write(&sidecar, format!("{}\n{}\n", digest, c_hex));
        return Ok(exe);
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        if !quiet {
            eprintln!("error: cannot create `{}`: {}", dir.display(), e);
        }
        return Err(1);
    }
    let c_file = dir.join(format!("{}.c", stem));
    if let Err(e) = std::fs::write(&c_file, &bundle.c_source) {
        if !quiet {
            eprintln!("error: cannot write `{}`: {}", c_file.display(), e);
        }
        return Err(1);
    }
    let mut extras = vec![];
    let foreign_cache = dir.join("foreign-cache");
    if let Some(rs_src) = &bundle.rust_source {
        let rs_file = dir.join(format!("{}.inline_rust.rs", stem));
        if let Err(e) = std::fs::write(&rs_file, rs_src) {
            if !quiet {
                eprintln!("error: cannot write `{}`: {}", rs_file.display(), e);
            }
            return Err(1);
        }
        match cremona_core::foreign::compile_rust_staticlib(
            &rs_file,
            &foreign_cache,
            &opts.profile,
            None,
        ) {
            Ok(ex) => extras.push(ex),
            Err(e) => {
                if !quiet {
                    eprintln!("error: {}", e);
                }
                return Err(1);
            }
        }
    }
    if let Some(kt_src) = &bundle.kotlin_source {
        let kt_file = dir.join(format!("{}.inline_kotlin.kt", stem));
        if let Err(e) = std::fs::write(&kt_file, kt_src) {
            if !quiet {
                eprintln!("error: cannot write `{}`: {}", kt_file.display(), e);
            }
            return Err(1);
        }
        match cremona_core::foreign::compile_kotlin_native_staticlib(
            &kt_file,
            &foreign_cache,
            &opts.profile,
            None,
        ) {
            Ok(ex) => extras.push(ex),
            Err(e) => {
                if !quiet {
                    eprintln!("error: {}", e);
                }
                return Err(1);
            }
        }
    }
    // OpenSSL-wasi prefix (S17): link libssl/libcrypto statically.
    if wasm_target() {
        if let Ok(dir) = std::env::var("CREMONA_WASM_OPENSSL_DIR") {
            if !dir.is_empty() {
                let base = Path::new(&dir);
                let mut archives = vec![];
                for name in ["lib/libssl.a", "lib/libcrypto.a"] {
                    let a = base.join(name);
                    if !a.exists() {
                        if !quiet {
                            eprintln!("error: OpenSSL wasi archive not found: {} (run scripts/wasm_openssl_build.sh)", a.display());
                        }
                        return Err(1);
                    }
                    archives.push(a);
                }
                extras.push(cremona_core::foreign::LinkExtra {
                    archives,
                    // wasip2 clang does not auto-link the emulated
                    // libs for the -D_WASI_EMULATED_* defines.
                    link_args: vec![
                        "-lwasi-emulated-getpid".to_string(),
                        "-lwasi-emulated-signal".to_string(),
                        "-lwasi-emulated-process-clocks".to_string(),
                    ],
                });
            }
        }
    }
    // Wasm static foreign archives (S18): user-supplied wasm .a files
    // linked statically; dynamic loading stays unavailable.
    if wasm_target() {
        if let Ok(list) = std::env::var("CREMONA_WASM_FOREIGN_ARCHIVES") {
            let mut archives = vec![];
            for pth in std::env::split_paths(&list) {
                if !pth.exists() {
                    if !quiet {
                        eprintln!("error: wasm foreign archive not found: {}", pth.display());
                    }
                    return Err(1);
                }
                archives.push(pth);
            }
            if !archives.is_empty() {
                extras.push(cremona_core::foreign::LinkExtra {
                    archives,
                    link_args: vec![],
                });
            }
        }
    }
    // Integrated component build: p2 + --export emits a component
    // (world cremona:kernel/kernel) instead of a command module.
    if wasip2_target() && !component_exports().is_empty() {
        return match build_component(&c_file, &exe, stem, opts, &checked, &extras) {
            Ok(()) => {
                let _ = std::fs::write(&sidecar, format!("{}\n{}\n", digest, c_hex));
                Ok(exe)
            }
            Err(e) => {
                if !quiet {
                    eprintln!("error: backend linking failed:\n{}", e);
                }
                Err(1)
            }
        };
    }
    if let Err(e) =
        codegen::cc_build_with_extras(&c_file, &exe, &opts.profile, opts.lto, &extras)
    {
        if !quiet {
            eprintln!("error: backend linking failed:\n{}", e);
        }
        return Err(1);
    }
    // Memoize only successful builds (a failed link must rebuild next time).
    let _ = std::fs::write(&sidecar, format!("{}\n{}\n", digest, c_hex));
    Ok(exe)
}

/// CRC-32 (IEEE, table built at runtime): stored-zip integrity.
fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, slot) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 == 1 {
                0xEDB88320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *slot = c;
    }
    let mut crc = 0xFFFFFFFFu32;
    for b in data {
        crc = table[((crc ^ (*b as u32)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFFFFFF
}

fn le16(v: u16, out: &mut Vec<u8>) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn le32(v: u32, out: &mut Vec<u8>) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// Stored (uncompressed) zip writer: deterministic (fixed 1980 timestamps),
/// no external tools. Returns the archive bytes.
fn zip_store(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = vec![];
    let mut central = vec![];
    for (name, data) in files {
        let nb = name.as_bytes();
        let crc = crc32(data);
        let len = data.len() as u32;
        let off = out.len() as u32;
        out.extend_from_slice(&[0x50, 0x4B, 0x03, 0x04]);
        le16(20, &mut out);
        le16(0, &mut out);
        le16(0, &mut out);
        le16(0, &mut out);
        le16(0, &mut out);
        le32(crc, &mut out);
        le32(len, &mut out);
        le32(len, &mut out);
        le16(nb.len() as u16, &mut out);
        le16(0, &mut out);
        out.extend_from_slice(nb);
        out.extend_from_slice(data);
        central.extend_from_slice(&[0x50, 0x4B, 0x01, 0x02]);
        le16(20, &mut central);
        le16(20, &mut central);
        le16(0, &mut central);
        le16(0, &mut central);
        le16(0, &mut central);
        le16(0, &mut central);
        le32(crc, &mut central);
        le32(len, &mut central);
        le32(len, &mut central);
        le16(nb.len() as u16, &mut central);
        le16(0, &mut central);
        le16(0, &mut central);
        le16(0, &mut central);
        le16(0, &mut central);
        le32(0, &mut central);
        le32(off, &mut central);
        central.extend_from_slice(nb);
    }
    let coff = out.len() as u32;
    let clen = central.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
    le16(0, &mut out);
    le16(0, &mut out);
    le16(files.len() as u16, &mut out);
    le16(files.len() as u16, &mut out);
    le32(clen, &mut out);
    le32(coff, &mut out);
    le16(0, &mut out);
    out
}

/// `cremona package`: build (refreshing the lock), then zip the entry tree
/// sources plus manifest and lock. Dep files outside the root ride along
/// under `external/<n>/` so the archive is self-contained.
fn cmd_package(path: &str) -> i32 {
    let exe = match build_exe(path, &opts_for(path, &[], false, false)) {
        Ok(e) => e,
        Err(c) => return c,
    };
    let _ = exe;
    let checked = match pipeline::front_end_file(Path::new(path)) {
        Ok(c) => c,
        Err(fd) => {
            eprintln!("{}", fd.render());
            return 1;
        }
    };
    let root = Path::new(path)
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let mut files: Vec<(String, Vec<u8>)> = vec![];
    let mut ext = 0u32;
    let mut seen: Vec<String> = vec![];
    let mut paths: Vec<String> = checked.files.iter().map(|f| f.name.clone()).collect();
    paths.sort();
    for name in paths {
        let data = match std::fs::read(&name) {
            Ok(d) => d,
            Err(_) => continue,
        };
        // Archive name: entry-relative paths stay put; absolute paths
        // (caches, other trees) ride under `external/<n>/` so machine
        // layout never leaks into the archive.
        let arc = if Path::new(&name).is_absolute() {
            let b = Path::new(&name)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file");
            ext += 1;
            format!("external/{}/{}", ext, b)
        } else {
            match Path::new(&name).strip_prefix(&root) {
                Ok(rel) if !rel.as_os_str().is_empty() => rel.display().to_string(),
                _ => name.clone(),
            }
        };
        if seen.contains(&arc) {
            continue;
        }
        seen.push(arc.clone());
        files.push((arc, data));
    }
    for extra in ["cremona.toml", "cremona.lock"] {
        let p = root.join(extra);
        if let Ok(d) = std::fs::read(&p) {
            if !seen.contains(&extra.to_string()) {
                files.push((extra.to_string(), d));
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let stem = Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("a");
    let archive = root.join(format!("{}-package.zip", stem));
    match std::fs::write(&archive, zip_store(&files)) {
        Ok(_) => {
            println!("packaged {} ({} files)", archive.display(), files.len());
            0
        }
        Err(e) => {
            eprintln!("error: cannot write `{}`: {}", archive.display(), e);
            1
        }
    }
}

/// `cremona install`: release-style build, then copy the binary into
/// `~/.local/bin` (created as needed).
fn cmd_install(path: &str) -> i32 {
    let exe = match build_exe(path, &opts_for(path, &[], false, false)) {
        Ok(e) => e,
        Err(c) => return c,
    };
    let home = match std::env::var("HOME") {
        Ok(h) => h,
        Err(_) => {
            eprintln!("error: HOME is not set");
            return 1;
        }
    };
    let dir = PathBuf::from(home).join(".local/bin");
    if std::fs::create_dir_all(&dir).is_err() {
        eprintln!("error: cannot create `{}`", dir.display());
        return 1;
    }
    let dest = dir.join(exe.file_name().unwrap_or_default());
    match std::fs::copy(&exe, &dest) {
        Ok(_) => {
            println!("installed {}", dest.display());
            0
        }
        Err(e) => {
            eprintln!("error: cannot install: {}", e);
            1
        }
    }
}

fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let (s, d) = (e.path(), dst.join(e.file_name()));
        if e.file_type()?.is_dir() {
            copy_tree(&s, &d)?;
        } else {
            std::fs::copy(&s, &d)?;
        }
    }
    Ok(())
}

/// Read the entry manifest (errors are usage errors, not finds).
fn entry_manifest(entry: &str) -> Result<cremona_core::manifest::Manifest, i32> {
    let root = Path::new(entry)
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let text = match std::fs::read_to_string(root.join("cremona.toml")) {
        Ok(t) => t,
        Err(_) => {
            eprintln!("error: no cremona.toml beside `{}`", entry);
            return Err(2);
        }
    };
    cremona_core::manifest::parse(&text).map_err(|e| {
        eprintln!("error: bad manifest: {}", e);
        2
    })
}

/// `cremona vendor`: copy manifest deps under `vendor/<name>/` and print
/// the replacement `path` lines (stdlib needs no vendoring: the
/// `CREMONA_STDLIB` override already covers hermetic layouts).
fn cmd_vendor(path: &str) -> i32 {
    let m = match entry_manifest(path) {
        Ok(m) => m,
        Err(c) => return c,
    };
    let root = Path::new(path)
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    // Resolve through the front end so git deps materialize in cache.
    match pipeline::front_end_file(Path::new(path)) {
        Ok(_) => {}
        Err(fd) => {
            eprintln!("{}", fd.render());
            return 1;
        }
    }
    let dest = root.join("vendor");
    for dep in &m.deps {
        let src = match &dep.path {
            Some(p) => root.join(p),
            None => {
                match cremona_core::manifest::git_cache_dir(&dep.git.clone().unwrap_or_default()) {
                    Some(d) => d,
                    None => {
                        eprintln!("error: cannot locate git dep `{}`", dep.name);
                        return 1;
                    }
                }
            }
        };
        let dst = dest.join(&dep.name);
        if copy_tree(&src, &dst).is_err() {
            eprintln!("error: cannot vendor `{}`", dep.name);
            return 1;
        }
        println!("{} = {{ path = \"vendor/{}\" }}", dep.name, dep.name);
    }
    println!("vendored {} dep(s) under {}", m.deps.len(), dest.display());
    0
}

/// `cremona update`: refresh the lock against current bounds (path deps
/// re-read versions; git-plus-version re-resolves its tag).
fn cmd_update(path: &str) -> i32 {
    let lock = {
        let mut d = Path::new(path)
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        if d.as_os_str().is_empty() {
            d = PathBuf::from(".");
        }
        d.join("cremona.lock")
    };
    let _ = std::fs::remove_file(&lock);
    match build_exe(path, &opts_for(path, &[], false, false)) {
        Ok(_) => {
            println!("updated {}", lock.display());
            0
        }
        Err(c) => c,
    }
}

/// Recompute every recorded digest (Nix-style verification, no daemon).
fn cmd_verify(path: &str) -> i32 {
    let checked = match pipeline::front_end_file(Path::new(path)) {
        Ok(c) => c,
        Err(fd) => {
            eprintln!("{}", fd.render());
            return 1;
        }
    };
    if let Err(e) = check_lock(path, &checked) {
        println!("drift: {}", e);
        return 1;
    }
    println!("lock ok");
    let stem = Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("a");
    let sidecar = sidecar_for(path, &target_dir(), stem);
    let digest = exe_digest(path, &checked);
    match std::fs::read_to_string(&sidecar) {
        Ok(s) if s.lines().next().is_some_and(|d| d.trim() == digest) => {
            println!("cache ok");
            0
        }
        Ok(_) => {
            println!("drift: cached exe digest differs (rebuild to refresh)");
            1
        }
        Err(_) => {
            println!("drift: no cache entry (build first)");
            1
        }
    }
}

/// Cache sidecar for one entry stem (filename disambiguator only).
fn sidecar_for(path: &str, dir: &Path, stem: &str) -> PathBuf {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut ph = DefaultHasher::new();
    path.hash(&mut ph);
    dir.join(format!("{}-{:x}.hash", stem, ph.finish()))
}

/// `cremona.lock` beside the entry directory (empty parent = cwd).
/// Canonical build identity (Bazel lesson: every input that can move
/// the output participates): version, C driver, compiler build, sources.
fn exe_digest(path: &str, checked: &cremona_core::sema::Checked) -> String {
    let mut buf = vec![];
    buf.extend_from_slice(path.as_bytes());
    buf.push(0);
    buf.extend_from_slice(VERSION.as_bytes());
    buf.push(0);
    buf.extend_from_slice(std::env::var("CREMONA_CC").unwrap_or_default().as_bytes());
    buf.push(0);
    buf.extend_from_slice(std::env::var("CREMONA_TARGET").unwrap_or_default().as_bytes());
    buf.push(0);
    buf.extend_from_slice(std::env::var("CREMONA_EXPORTS").unwrap_or_default().as_bytes());
    buf.push(0);
    buf.extend_from_slice(
        std::env::var("CREMONA_RUSTC")
            .unwrap_or_default()
            .as_bytes(),
    );
    buf.push(0);
    buf.extend_from_slice(
        std::env::var("CREMONA_KOTLINC_NATIVE")
            .unwrap_or_default()
            .as_bytes(),
    );
    buf.push(0);
    // The compiler itself is an input: rebuilt binaries must not
    // serve pre-fix executables for unchanged sources.
    if let Ok(md) = std::env::current_exe()
        .and_then(|p| std::fs::metadata(&p))
        .and_then(|m| m.modified())
    {
        buf.extend_from_slice(format!("{:?}", md).as_bytes());
    }
    buf.push(0);
    let mut files: Vec<(&str, &str)> = checked
        .files
        .iter()
        .map(|f| (f.name.as_str(), f.text.as_str()))
        .collect();
    files.sort();
    for (n, t) in files {
        buf.extend_from_slice(n.as_bytes());
        buf.push(0);
        buf.extend_from_slice(t.as_bytes());
        buf.push(0);
    }
    for (n, v) in &checked.dep_locks {
        buf.extend_from_slice(n.as_bytes());
        buf.push(0);
        buf.extend_from_slice(v.as_bytes());
        buf.push(0);
    }
    cremona_core::sha256::hex(&buf)
}

fn lock_path_for(entry: &str) -> PathBuf {
    let mut d = Path::new(entry)
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_default();
    if d.as_os_str().is_empty() {
        d = PathBuf::from(".");
    }
    d.join("cremona.lock")
}

fn file_hex(text: &str) -> String {
    cremona_core::sha256::hex(text.as_bytes())
}

/// Write the source lock after a successful front end.
fn write_lock(entry: &str, checked: &cremona_core::sema::Checked) -> std::io::Result<()> {
    let mut out = format!(
        "# generated by `cremona build`; do not edit\ncremona {}\n",
        VERSION
    );
    for f in &checked.files {
        out.push_str(&format!("file {} {}\n", f.name, file_hex(&f.text)));
    }
    let mut deps = checked.dep_locks.clone();
    deps.sort();
    for (name, version) in &deps {
        out.push_str(&format!("dep {} {}\n", name, version));
    }
    std::fs::write(lock_path_for(entry), out)
}

/// Verify the working tree against an existing lock.
fn check_lock(entry: &str, checked: &cremona_core::sema::Checked) -> Result<(), String> {
    let body = std::fs::read_to_string(lock_path_for(entry))
        .map_err(|_| "no cremona.lock found".to_string())?;
    let mut want: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut version = String::new();
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(3, ' ');
        match parts.next() {
            Some("cremona") => version = parts.next().unwrap_or_default().to_string(),
            Some("file") => {
                let name = parts.next().unwrap_or_default().to_string();
                let hash = parts.next().unwrap_or_default().to_string();
                want.insert(name, hash);
            }
            Some("dep") => {
                let name = parts.next().unwrap_or_default().to_string();
                let version = parts.next().unwrap_or_default().to_string();
                want.insert(format!("dep:{}", name), version);
            }
            _ => {}
        }
    }
    if version != VERSION {
        return Err(format!("lock wants cremona {}, have {}", version, VERSION));
    }
    for f in &checked.files {
        match want.get(&f.name) {
            Some(h) if *h == file_hex(&f.text) => {}
            Some(_) => return Err(format!("source changed: {}", f.name)),
            None => return Err(format!("source not locked: {}", f.name)),
        }
    }
    for (name, version) in &checked.dep_locks {
        match want.get(&format!("dep:{}", name)) {
            Some(v) if v == version => {}
            Some(_) => return Err(format!("dependency changed: {}", name)),
            None => return Err(format!("dependency not locked: {}", name)),
        }
    }
    Ok(())
}

fn cmd_build(path: &str, _exe: PathBuf, frozen: bool, cli_args: &[String]) -> i32 {
    match build_exe(path, &opts_for(path, cli_args, false, frozen)) {
        Ok(exe) => {
            println!("built {}", exe.display());
            0
        }
        Err(c) => c,
    }
}

fn cmd_watch(path: &str) -> i32 {
    use std::time::{Duration, SystemTime};
    let p = PathBuf::from(path);
    let mut last: Option<SystemTime> = None;
    loop {
        let cur = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
        if cur != last {
            last = cur;
            let code = cmd_run(path, vec![], false, &[]);
            if code != 0 {
                eprintln!("watch: exit {}", code);
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn cmd_fmt(path: &str) -> i32 {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: cannot read `{}`: {}", path, e);
            return 1;
        }
    };
    let out = cremona_core::fmt::format_source(&src);
    match std::fs::write(path, out) {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("error: cannot write `{}`: {}", path, e);
            1
        }
    }
}

fn cmd_run(path: &str, script_argv: Vec<String>, frozen: bool, cli_args: &[String]) -> i32 {
    let exe = match build_exe(path, &opts_for(path, cli_args, false, frozen)) {
        Ok(e) => e,
        Err(c) => return c,
    };
    if wasip2_target() && !component_exports().is_empty() {
        eprintln!(
            "error: component build (--export) has no `_start` to run;              call its exports from a host (see scripts/wasm_component_spike.sh)"
        );
        return 2;
    }
    if wasithreads_target() {
        eprintln!(
            "error: built `{}` for wasm32-wasip1-threads; the wasmtime CLI \
             provides no `wasi::thread-spawn` host - run it via \
             scripts/wasm_thread_host.py",
            exe.display()
        );
        return 2;
    }
    if wasm_target() {
        return match codegen::find_program("wasmtime") {
            Some(wm) => {
                let mut cmd = Command::new(&wm);
                if wasip2_target() {
                    // Wasmtime 48 denies sockets/DNS by default.
                    cmd.arg("-Sinherit-network").arg("-Sallow-ip-name-lookup");
                }
                cmd.arg(&exe).args(&script_argv);
                match cmd.status() {
                    Ok(st) => st.code().unwrap_or(1),
                    Err(e) => {
                        eprintln!("error: cannot execute `{}`: {}", exe.display(), e);
                        1
                    }
                }
            }
            None => {
                if wasip2_target() {
                    eprintln!(
                        "error: built `{}` for wasm32-wasip2; install wasmtime to run it (`wasmtime run -Sinherit-network -Sallow-ip-name-lookup {}`)",
                        exe.display(),
                        exe.display()
                    );
                } else {
                    eprintln!(
                        "error: built `{}` for wasm32-wasi; install wasmtime to run it (`wasmtime {}`)",
                        exe.display(),
                        exe.display()
                    );
                }
                1
            }
        };
    }
    match Command::new(&exe).args(&script_argv).status() {
        Ok(st) => st.code().unwrap_or(1),
        Err(e) => {
            eprintln!("error: cannot execute `{}`: {}", exe.display(), e);
            1
        }
    }
}

/// Script arguments after `--` (`cremona run f.cremona -- a b` become the
/// script's `args`). Bare trailing flags are rejected to reserve the space.
fn script_argv(args: &[String]) -> Vec<String> {
    let rest = if args.len() > 2 { &args[2..] } else { &[] };
    if rest.first().is_some_and(|a| a == "--") {
        return rest[1..].to_vec();
    }
    if rest.iter().any(|a| a.starts_with('-') && *a != "--watch") {
        eprintln!("error: script arguments need `--` first (`cremona run f.cremona -- args...`)");
        std::process::exit(2);
    }
    rest.to_vec()
}

/// Evaluate a scriptlet: `cremona -e 'expr'` wraps it as `println(expr);`
/// (anything with `;`/braces runs as statements instead).
fn cmd_eval(expr: Option<&str>) -> i32 {
    let expr = match expr {
        Some(e) => e,
        None => {
            eprintln!("error: missing expression (`cremona -e 'expr'`)");
            return 2;
        }
    };
    let looks_like_stmts =
        expr.contains(';') || expr.contains('{') || expr.contains('}') || expr.contains('\n');
    let src = if looks_like_stmts {
        format!("{}\n", expr)
    } else {
        format!("println(({}));\n", expr)
    };
    let dir = target_dir();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("error: cannot create `{}`: {}", dir.display(), e);
        return 1;
    }
    let path = dir.join("eval.cremona");
    if std::fs::write(&path, src).is_err() {
        eprintln!("error: cannot write `{}`", path.display());
        return 1;
    }
    cmd_run(&path.to_string_lossy(), vec![], false, &[])
}

// ---------- fixture test suite ----------

struct Fixture {
    /// Entry file (flat fixture, or `main.{cremona,vv,vvt}` of a multi-file dir).
    path: PathBuf,
    /// Stem for generated C/exe names (flat: file stem; multi-file: dir name).
    stem: String,
    kind: &'static str, // pass | fail | run
}

fn collect_fixtures(root: &Path) -> Vec<Fixture> {
    let mut out = vec![];
    for kind in [
        "compile-pass",
        "compile-fail",
        "runtime",
        "conformance",
        "regression",
    ] {
        let dir = root.join(kind);
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.extension()
                .and_then(|s| s.to_str())
                .is_some_and(|e| ["cremona", "vv", "vvt"].contains(&e))
            {
                let stem = p
                    .file_stem()
                    .and_then(|x| x.to_str())
                    .unwrap_or("t")
                    .to_string();
                out.push(Fixture {
                    path: p,
                    stem,
                    kind: if kind == "compile-fail" {
                        "fail"
                    } else {
                        "pass"
                    },
                });
            }
        }
    }
    // Multi-file projects: `multi-file/<name>/main.{cremona,vv,vvt}`.
    // Fail kind when `main.*.error` exists, else pass.
    let multi = root.join("multi-file");
    if let Ok(entries) = std::fs::read_dir(&multi) {
        for e in entries.flatten() {
            let dir = e.path();
            if !dir.is_dir() {
                continue;
            }
            let entry = ["main.cremona", "main.vv", "main.vvt"]
                .iter()
                .map(|f| dir.join(f))
                .find(|p| p.is_file());
            let entry = match entry {
                Some(p) => p,
                None => continue,
            };
            let stem = dir
                .file_name()
                .and_then(|x| x.to_str())
                .unwrap_or("t")
                .to_string();
            let mut side = entry.as_os_str().to_owned();
            side.push(".error");
            let kind = if Path::new(&side).is_file() {
                "fail"
            } else {
                "pass"
            };
            out.push(Fixture {
                path: entry,
                stem,
                kind,
            });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

fn sidecar(path: &Path, ext: &str) -> Option<String> {
    let mut p = path.as_os_str().to_owned();
    p.push(ext);
    std::fs::read_to_string(Path::new(&p))
        .ok()
        .map(|s| s.trim().to_string())
}

/// Dependency tree from recorded import edges (cycle-safe).
fn cmd_tree(path: &str) -> i32 {
    let checked = match pipeline::front_end_file(Path::new(path)) {
        Ok(c) => c,
        Err(fd) => {
            eprintln!("{}", fd.render());
            return 1;
        }
    };
    let mut kids: std::collections::HashMap<&str, Vec<&str>> = std::collections::HashMap::new();
    for (a, b) in &checked.edges {
        kids.entry(a.as_str()).or_default().push(b.as_str());
    }
    for v in kids.values_mut() {
        v.sort();
    }
    fn show(
        kids: &std::collections::HashMap<&str, Vec<&str>>,
        node: &str,
        depth: usize,
        seen: &mut Vec<String>,
    ) {
        println!("{}{}", "  ".repeat(depth), node);
        if seen.contains(&node.to_string()) {
            return;
        }
        seen.push(node.to_string());
        if let Some(next) = kids.get(node) {
            for c in next {
                show(kids, c, depth + 1, seen);
            }
        }
        seen.pop();
    }
    let root = if checked.edges.is_empty() {
        path.to_string()
    } else {
        checked
            .edges
            .iter()
            .map(|(a, _)| a.clone())
            .find(|a| !checked.edges.iter().any(|(_, b)| b == a))
            .unwrap_or_else(|| path.to_string())
    };
    let mut seen = vec![];
    show(&kids, &root, 0, &mut seen);
    0
}

fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '"' => o.push_str("\\\""),
            '\n' => o.push_str("\\n"),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// Machine-readable crate metadata (format version 1).
fn cmd_metadata(path: &str) -> i32 {
    let checked = match pipeline::front_end_file(Path::new(path)) {
        Ok(c) => c,
        Err(fd) => {
            eprintln!("{}", fd.render());
            return 1;
        }
    };
    let mut out = String::from("{\"format_version\":1,");
    out.push_str(&format!("\"entry\":{},", json_str(path)));
    out.push_str("\"files\":[");
    let mut files: Vec<(&str, usize)> = checked
        .files
        .iter()
        .map(|f| (f.name.as_str(), f.text.len()))
        .collect();
    files.sort();
    for (i, (n, len)) in files.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!("{{\"path\":{},\"bytes\":{}}}", json_str(n), len));
    }
    out.push_str("],\"deps\":[");
    let mut deps = checked.dep_locks.clone();
    deps.sort();
    for (i, (n, v)) in deps.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"name\":{},\"version\":{}}}",
            json_str(n),
            json_str(v)
        ));
    }
    out.push_str("],\"edges\":[");
    let mut edges = checked.edges.clone();
    edges.sort();
    for (i, (a, b)) in edges.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"from\":{},\"to\":{}}}",
            json_str(a),
            json_str(b)
        ));
    }
    out.push_str("]}");
    println!("{}", out);
    0
}

/// Fenced Cremona snippets harvested from one Markdown file.
/// `no-test` fences skip (fragments, multi-file halves, error displays).
fn harvest_fences(md: &str) -> Vec<(String, bool)> {
    let mut out = vec![];
    let lines: Vec<&str> = md.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let head = lines[i].trim();
        if head.starts_with("```cremona") {
            let skip = head.contains("no-test");
            i += 1;
            let mut body = String::new();
            while i < lines.len() && !lines[i].trim().starts_with("```") {
                body.push_str(lines[i]);
                body.push('\n');
                i += 1;
            }
            out.push((body, skip));
        }
        i += 1;
    }
    out
}

/// Shared pass-fixture runner: front end, lower, link, execute, and
/// compare stdout/exit. Used by `test`, `test --doc`, and examples.
fn run_pass_file(
    path: &Path,
    stem: &str,
    exp_out: Option<&str>,
    exp_exit: i32,
) -> (bool, Vec<String>) {
    let name = path.display().to_string();
    let mut lines = vec![];
    let checked = match pipeline::front_end_file(path) {
        Ok(c) => c,
        Err(fd) => {
            lines.push(format!(
                "FAIL {} (unexpected compile error):\n{}",
                name,
                fd.render()
            ));
            return (false, lines);
        }
    };
    let bundle = match codegen::lower_bundle(&checked) {
        Ok(b) => b,
        Err(ice) => {
            lines.push(format!("FAIL {} (ICE: {})", name, ice.0));
            return (false, lines);
        }
    };
    let dir = target_dir().join("fixtures");
    let _ = std::fs::create_dir_all(&dir);
    let c_file = dir.join(format!("{}.c", stem));
    let exe = dir.join(stem);
    if std::fs::write(&c_file, &bundle.c_source).is_err() {
        lines.push(format!("FAIL {} (cannot write C)", name));
        return (false, lines);
    }
    let mut extras = vec![];
    let foreign_cache = dir.join("foreign-cache");
    if let Some(rs_src) = &bundle.rust_source {
        let rs_file = dir.join(format!("{}.inline_rust.rs", stem));
        let _ = std::fs::write(&rs_file, rs_src);
        match cremona_core::foreign::compile_rust_staticlib(
            &rs_file,
            &foreign_cache,
            "release",
            None,
        ) {
            Ok(ex) => extras.push(ex),
            Err(e) => {
                lines.push(format!("FAIL {} ({})", name, e));
                return (false, lines);
            }
        }
    }
    if let Some(kt_src) = &bundle.kotlin_source {
        let kt_file = dir.join(format!("{}.inline_kotlin.kt", stem));
        let _ = std::fs::write(&kt_file, kt_src);
        match cremona_core::foreign::compile_kotlin_native_staticlib(
            &kt_file,
            &foreign_cache,
            "release",
            None,
        ) {
            Ok(ex) => extras.push(ex),
            Err(e) => {
                lines.push(format!("FAIL {} ({})", name, e));
                return (false, lines);
            }
        }
    }
    if let Err(e) = codegen::cc_build_with_extras(&c_file, &exe, "release", false, &extras) {
        lines.push(format!("FAIL {} (link failed: {})", name, e));
        return (false, lines);
    }
    let output = match Command::new(&exe).output() {
        Ok(o) => o,
        Err(e) => {
            lines.push(format!("FAIL {} (cannot run: {})", name, e));
            return (false, lines);
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let code = output.status.code().unwrap_or(-1);
    if exp_out.map(|e| e == stdout).unwrap_or(true) && code == exp_exit {
        (true, lines)
    } else {
        lines.push(format!(
            "FAIL {} (expected stdout {:?} exit {}, got {:?} exit {})",
            name, exp_out, exp_exit, stdout, code
        ));
        (false, lines)
    }
}

/// One machine-applicable rewrite: (start, end, replacement) plus a
/// text assertion so a surprising span never corrupts a file.
fn fix_rule(code: &str, text: &str, span: (usize, usize)) -> Option<(usize, usize, String)> {
    let (a, b) = span;
    let got = text.get(a..b)?;
    match code {
        // ` as T` suffix deletes verbatim.
        "W1003" if got.starts_with(" as ") => Some((a, b, String::new())),
        // Leading `print` (call spans start at the callee) gains `ln`.
        "W1002"
            if got.starts_with("print")
                && got[5..].starts_with(|c: char| !c.is_alphanumeric() && c != '_') =>
        {
            Some((a, a + 5, "println".to_string()))
        }
        // `.clone` plus its asserted `()` tail deletes verbatim.
        "W1005" if got.starts_with(".clone") && text.get(b..b + 2).is_some_and(|t| t == "()") => {
            Some((a, b + 2, String::new()))
        }
        // Numeric suffix deprecation: rewrite the suffix token only.
        "W1006" if got == "i64" => Some((a, b, " as Int64".to_string())),
        "W1006" if got == "i32" => Some((a, b, " as Int32".to_string())),
        // `f64` on a float is a no-op: drop it.
        "W1006" if got == "f64" => Some((a, b, String::new())),
        _ => None,
    }
}

/// Auto-apply machine-applicable lints (cargo-fix lesson): W1002, W1003,
/// W1005, W1006 only (never E-codes, never ambiguous ties). Fixpoint of 3
/// passes; files rewrite only when every applied rule asserted.
fn cmd_fix(path: &str, verbose: bool) -> i32 {
    let mut fixed = 0u32;
    for _ in 0..3 {
        // Warnings ride on success (imp) or as denied errors (exp mode
        // flips the flag but keeps the W code); harvest by code either way.
        // Genuine E diagnostics are never fix candidates.
        let mut jobs: Vec<(String, usize, usize, String)> = vec![];
        match pipeline::front_end_file(Path::new(path)) {
            Ok(c) => {
                for d in &c.warnings {
                    if d.code.starts_with('W') {
                        if let Some(f) = d
                            .file
                            .clone()
                            .or_else(|| c.files.first().map(|s| s.name.clone()))
                        {
                            jobs.push((f, d.span.start, d.span.end, d.code.to_string()));
                        }
                    }
                }
            }
            Err(fd) => {
                for d in &fd.diags {
                    if !d.code.starts_with('W') {
                        continue;
                    }
                    let fname = d
                        .file
                        .clone()
                        .or_else(|| fd.files.first().map(|s| s.name.clone()));
                    if let Some(f) = fname {
                        jobs.push((f, d.span.start, d.span.end, d.code.to_string()));
                    }
                }
            }
        }
        if jobs.is_empty() {
            break;
        }
        // Group by file, apply back-to-front.
        let mut by_file: std::collections::HashMap<String, Vec<(usize, usize, String)>> =
            std::collections::HashMap::new();
        for (f, a, b, c) in jobs {
            by_file.entry(f).or_default().push((a, b, c));
        }
        let mut names: Vec<String> = by_file.keys().cloned().collect();
        names.sort();
        let mut applied = 0u32;
        for name in names {
            let text = match std::fs::read_to_string(&name) {
                Ok(t) => t,
                Err(_) => continue,
            };
            let mut edits: Vec<(usize, usize, String)> = vec![];
            let mut ok = true;
            for (a, b, code) in &by_file[&name] {
                match fix_rule(code, &text, (*a, *b)) {
                    Some(e) => edits.push(e),
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if !ok || edits.is_empty() {
                continue;
            }
            edits.sort_by_key(|x| std::cmp::Reverse(x.0));
            let n = edits.len() as u32;
            let mut out = text;
            for (a, b, r) in edits {
                out.replace_range(a..b, &r);
            }
            if std::fs::write(&name, out).is_ok() {
                applied += n;
            }
        }
        if applied == 0 {
            break;
        }
        fixed += applied;
    }
    // Final verdict: errors remaining?
    match pipeline::front_end_file(Path::new(path)) {
        Ok(_) => {
            if verbose {
                println!("fixed {} lint(s)", fixed);
            }
            0
        }
        Err(fd) => {
            let errs: Vec<_> = fd
                .diags
                .iter()
                .filter(|d| !d.warning && !d.info)
                .collect();
            if errs.is_empty() {
                if verbose {
                    println!("fixed {} lint(s)", fixed);
                }
                0
            } else {
                eprintln!("{}", fd.render());
                1
            }
        }
    }
}

/// Doc suite (rustdoc lesson): every runnable README fence plus every
/// `examples/*.cremona` must compile and run; examples pin `.stdout`.
fn cmd_test_doc(dir: Option<&str>) -> i32 {
    let root = PathBuf::from(dir.unwrap_or("."));
    let mut pass = 0u32;
    let mut fail = 0u32;
    let readme = root.join("README.md");
    match std::fs::read_to_string(&readme) {
        Ok(md) => {
            for (n, (body, skip)) in harvest_fences(&md).iter().enumerate() {
                if *skip {
                    continue;
                }
                let name = format!("{}#fence{}", readme.display(), n);
                let tmp = target_dir().join(format!("doc-fence-{}.cremona", n));
                if std::fs::write(&tmp, body).is_err() {
                    println!("FAIL {} (cannot stage)", name);
                    fail += 1;
                    continue;
                }
                // Doc fences assert clean execution only (exit 0); inline
                // `// value` comments are prose, not oracles.
                let (ok, lines) = run_pass_file(&tmp, &format!("doc-fence-{}", n), None, 0);
                for l in lines {
                    println!("{}", l);
                }
                if ok {
                    println!("ok {}", name);
                    pass += 1;
                } else {
                    println!("FAIL {} (see mismatch above)", name);
                    fail += 1;
                }
            }
        }
        Err(_) => {
            eprintln!("error: no README.md under {}", root.display());
            return 1;
        }
    }
    if let Ok(entries) = std::fs::read_dir(root.join("examples")) {
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("cremona"))
            .collect();
        paths.sort();
        for p in paths {
            let stem = format!(
                "doc-example-{}",
                p.file_stem().and_then(|s| s.to_str()).unwrap_or("t")
            );
            let exp = sidecar(&p, ".stdout");
            let (ok, lines) = run_pass_file(&p, &stem, exp.as_deref(), 0);
            for l in lines {
                println!("{}", l);
            }
            if ok {
                println!("ok {}", p.display());
                pass += 1;
            } else {
                println!("FAIL {} (see mismatch above)", p.display());
                fail += 1;
            }
        }
    }
    println!("{} passed, {} failed (doc suite)", pass, fail);
    if fail > 0 {
        1
    } else {
        0
    }
}

fn test_flag(args: &[String], name: &str) -> Option<String> {
    let dash = args.iter().position(|a| a == "--").unwrap_or(args.len());
    args[..dash]
        .windows(2)
        .find(|w| w[0] == name)
        .map(|w| w[1].clone())
}

fn cmd_test(args: &[String]) -> i32 {
    let dir = args
        .get(1)
        .filter(|s| !s.starts_with("--"))
        .map(|s| s.as_str());
    let root = PathBuf::from(dir.unwrap_or("cremona-tests"));
    let fixtures = collect_fixtures(&root);
    if fixtures.is_empty() {
        eprintln!("error: no fixtures found under {}", root.display());
        return 1;
    }
    // Parallelism (à la carte lesson, ordered output): workers run
    // fixtures, the driver prints path-sorted lines for determinism.
    let jobs: usize = test_flag(args, "--jobs")
        .and_then(|s| s.parse().ok())
        .filter(|n| *n > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
        });
    let bench = args.iter().any(|a| a == "--bench");
    let bench_max: Option<u64> = test_flag(args, "--bench-max-ms").and_then(|s| s.parse().ok());
    let mut pass = 0u32;
    let mut fail = 0u32;
    let mut bench_rows: Vec<(String, u128)> = vec![];

    // pass/run: build + execute + verify stdout/exit. Workers run
    // fixtures in parallel; the driver prints path-sorted lines so
    // output stays deterministic. Stems gain a worker index so no two
    // threads share C/exe paths.
    let dir = target_dir().join("fixtures");
    let _ = std::fs::create_dir_all(&dir);
    let chunk = (fixtures.len() + jobs.max(1) - 1) / jobs.max(1);
    let mut rows: Vec<FixtureRow> = vec![];
    std::thread::scope(|scope| {
        let mut handles = vec![];
        for (ci, group) in fixtures.chunks(chunk.max(1)).enumerate() {
            let base = ci * chunk.max(1);
            handles.push(scope.spawn(move || {
                let mut out = vec![];
                for (k, f) in group.iter().enumerate() {
                    let name = f.path.display().to_string();
                    if f.kind == "fail" {
                        let expected = sidecar(&f.path, ".error");
                        match pipeline::front_end_file(&f.path) {
                            Ok(_) => out.push((
                                base + k,
                                name.clone(),
                                false,
                                vec![format!(
                                    "FAIL {} (expected compile failure, compiled ok)",
                                    name
                                )],
                                None,
                            )),
                            Err(fd) => {
                                let codes = fd.codes();
                                let ok = match &expected {
                                    Some(e) => codes.iter().any(|c| *c == e),
                                    None => true,
                                };
                                if ok {
                                    out.push((
                                        base + k,
                                        name.clone(),
                                        true,
                                        vec![format!("ok {} (rejected {:?})", name, codes)],
                                        None,
                                    ));
                                } else {
                                    out.push((
                                        base + k,
                                        name.clone(),
                                        false,
                                        vec![format!(
                                            "FAIL {} (expected {}, got {:?})\n{}",
                                            name,
                                            expected.unwrap(),
                                            codes,
                                            fd.render()
                                        )],
                                        None,
                                    ));
                                }
                            }
                        }
                        continue;
                    }
                    if std::fs::read_to_string(&f.path).is_err() {
                        out.push((
                            base + k,
                            name.clone(),
                            false,
                            vec![format!("FAIL {} (cannot read)", name)],
                            None,
                        ));
                        continue;
                    }
                    let exp_out = sidecar(&f.path, ".stdout");
                    let exp_exit: i32 = sidecar(&f.path, ".exit")
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                    let stem = format!("{}-{}", f.stem, base + k);
                    let (ok, lines) = run_pass_file(&f.path, &stem, exp_out.as_deref(), exp_exit);
                    let mut timed = None;
                    if ok && bench {
                        let exe = target_dir().join("fixtures").join(&stem);
                        let mut ms = vec![];
                        for _ in 0..3 {
                            let t = std::time::Instant::now();
                            let _ = std::process::Command::new(&exe).output();
                            ms.push(t.elapsed().as_millis());
                        }
                        ms.sort();
                        timed = Some(ms[1]);
                    }
                    let mut all = lines;
                    if ok {
                        all.push(format!("ok {}", name));
                    }
                    out.push((base + k, name, ok, all, timed));
                }
                out
            }));
        }
        for h in handles {
            rows.extend(h.join().unwrap());
        }
    });
    rows.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    for (_, name, ok, lines, timed) in &rows {
        for l in lines {
            println!("{}", l);
        }
        if *ok {
            pass += 1;
        } else {
            fail += 1;
        }
        if bench {
            if let Some(ms) = timed {
                bench_rows.push((name.clone(), *ms));
            }
        }
    }
    if bench {
        bench_rows.sort();
        for (name, ms) in &bench_rows {
            println!("bench {} {}ms (median of 3)", name, ms);
            if bench_max.is_some_and(|m| (*ms as u64) > m) {
                println!("FAIL {} (over {}ms bound)", name, bench_max.unwrap());
                fail += 1;
            }
        }
    }
    // fix corpus: `fix/*.cremona` rewrites to its `.fixed` sidecar.
    // Staged under target/ so sources stay pristine.
    let fix_root = root.join("fix");
    if let Ok(entries) = std::fs::read_dir(&fix_root) {
        let mut names: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().and_then(|s| s.to_str()) == Some("cremona")
                    && !p.to_string_lossy().ends_with(".fixed.cremona")
            })
            .collect();
        names.sort();
        for src in names {
            let stem = src
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("t")
                .to_string();
            let stage = target_dir().join(format!("fix-{}.cremona", stem));
            let want =
                std::fs::read_to_string(src.with_extension("cremona.fixed")).unwrap_or_default();
            let before = std::fs::read_to_string(&src).unwrap_or_default();
            if std::fs::write(&stage, &before).is_err() {
                println!("FAIL fix/{} (cannot stage)", stem);
                fail += 1;
                continue;
            }
            let code = cmd_fix(&stage.to_string_lossy(), false);
            let after = std::fs::read_to_string(&stage).unwrap_or_default();
            if code == 0 && after == want {
                println!("ok fix/{}", stem);
                pass += 1;
            } else {
                println!("FAIL fix/{} (code {}, mismatch)", stem, code);
                fail += 1;
            }
        }
    }
    println!(
        "{} passed, {} failed ({} fixtures)",
        pass,
        fail,
        pass + fail
    );
    if fail > 0 {
        1
    } else {
        0
    }
}

// ---------- interactive session (J7) ----------
//
// Model: definitions (`fun`/`struct`/`enum`) persist across entries and
// recompile every round; statement/expression entries are wrapped in a
// fresh `__rN` function and only the latest runs (no replay). `val`/`var`
// entries evaluate once and are discarded (later entries cannot see them).
// Errors never drop the session: failed entries roll back.
// Line editing is plain stdin (no rustyline: keeps builds hermetic/offline).

/// One persisted definition, sliced from its entry text by span.
struct ReplItem {
    kind: &'static str,
    name: String,
    text: String,
}

struct ReplSession {
    imports: Vec<String>,
    items: Vec<ReplItem>,
    counter: u32,
}

impl ReplSession {
    /// Session source: imports, definitions, latest snippet driver.
    /// `snippet` is `Some(entry)` to run, `None` for definitions-only.
    fn render(&self, snippet: Option<&str>, echo: bool) -> String {
        let mut s = String::new();
        for imp in &self.imports {
            s.push_str(imp);
            s.push('\n');
        }
        for it in &self.items {
            s.push_str(&it.text);
            s.push('\n');
        }
        match snippet {
            Some(entry) => {
                // Echo form prints bare-expression values (`1 + 2` shows
                // `3`); anything else runs as written.
                let body = if echo {
                    format!("println(({}));\n0\n", entry)
                } else {
                    format!("{}\n0\n", entry)
                };
                s.push_str(&format!(
                    "fun __r{}(): Int32 {{\n{}}}\n",
                    self.counter, body
                ));
                s.push_str(&format!("fun main() {{\n__r{}();\n}}\n", self.counter));
            }
            None => {
                s.push_str("fun main() {\n}\n");
            }
        }
        s
    }
}

/// Brace depth over one line, aware of strings/comments (heuristic for
/// continuation prompts; miscounts only on exotic nesting).
fn scan_line(
    line: &str,
    depth: &mut i32,
    in_block: &mut i32,
    in_str: &mut bool,
    triple: &mut bool,
) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if *in_str {
            if c == '\\' {
                i += 2;
                continue;
            }
            if c == '"' {
                if *triple {
                    if i + 2 < bytes.len() && bytes[i + 1] == b'"' && bytes[i + 2] == b'"' {
                        *in_str = false;
                        *triple = false;
                        i += 3;
                        continue;
                    }
                } else {
                    *in_str = false;
                }
            }
            i += 1;
            continue;
        }
        if *in_block > 0 {
            if c == '/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                *in_block += 1;
                i += 2;
                continue;
            }
            if c == '*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                *in_block -= 1;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            break;
        }
        if c == '/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            *in_block = 1;
            i += 2;
            continue;
        }
        if c == '"' {
            if i + 2 < bytes.len() && bytes[i + 1] == b'"' && bytes[i + 2] == b'"' {
                *in_str = true;
                *triple = true;
                i += 3;
                continue;
            }
            *in_str = true;
            *triple = false;
            i += 1;
            continue;
        }
        if c == '{' {
            *depth += 1;
        } else if c == '}' {
            *depth -= 1;
        }
        i += 1;
    }
}

/// Slice `[start, end)` bytes from entry text (span-stamped, same buffer).
fn slice_of(entry: &str, start: usize, end: usize) -> String {
    entry.get(start..end).unwrap_or("").trim().to_string()
}

fn cmd_repl() -> i32 {
    use std::io::{BufRead, IsTerminal, Write};
    use cremona_core::source::Source;

    let interactive = std::io::stdin().is_terminal();
    if interactive {
        println!("cremona repl - definitions persist, snippets run once. `:help` for commands.");
    }
    let dir = target_dir();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("error: cannot create `{}`: {}", dir.display(), e);
        return 1;
    }
    let session_path = dir.join("repl_session.cremona");
    let session_file = session_path.to_string_lossy().to_string();

    let mut session = ReplSession {
        imports: vec![],
        items: vec![],
        counter: 0,
    };
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let mut depth = 0i32;
    let mut in_block = 0i32;
    let mut in_str = false;
    let mut triple = false;
    let mut buf = String::new();
    let mut first_line = true;
    loop {
        if (first_line || depth != 0 || in_block != 0 || in_str) && interactive {
            print!("{}", if first_line { "cremona> " } else { "... " });
            let _ = std::io::stdout().flush();
        }
        let line = match lines.next() {
            Some(Ok(l)) => l,
            Some(Err(e)) => {
                eprintln!("error: cannot read stdin: {}", e);
                return 1;
            }
            None => break,
        };
        if !buf.is_empty() {
            buf.push('\n');
        }
        // Explicit continuation: a trailing `\` joins the next line
        // (for multi-item entries, e.g. a struct plus its functions).
        let continued = line.ends_with('\\') && !line.ends_with("\\\\");
        let piece = if continued {
            &line[..line.len() - 1]
        } else {
            &line[..]
        };
        buf.push_str(piece);
        scan_line(piece, &mut depth, &mut in_block, &mut in_str, &mut triple);
        first_line = false;
        if continued || depth > 0 || in_block != 0 || in_str {
            continue;
        }
        // Complete entry.
        first_line = true;
        depth = 0;
        let entry = std::mem::take(&mut buf);
        let trimmed = entry.trim().to_string();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == ":quit" || trimmed == ":q" {
            break;
        }
        if trimmed == ":reset" {
            session = ReplSession {
                imports: vec![],
                items: vec![],
                counter: 0,
            };
            if interactive {
                println!("session reset");
            }
            continue;
        }
        if trimmed == ":help" {
            println!("entries: `fun`/`struct`/`enum` persist (redefine by name); anything else runs once.");
            println!("imports persist (`import a::b::x;`). `fun main` and `module` are rejected.");
            println!("commands: :help :reset :quit");
            continue;
        }
        if trimmed.starts_with(':') {
            eprintln!(
                "error: unknown command `{}` (`:help` lists commands)",
                trimmed
            );
            continue;
        }
        // Classify: items (persist) vs snippet (run once).
        let probe = Source::new("<repl>".to_string(), entry.clone());
        let as_unit = pipeline::parse_unit(&probe).ok();
        let has_items = as_unit
            .as_ref()
            .map(|p| !p.funs.is_empty() || !p.structs.is_empty() || !p.enums.is_empty())
            .unwrap_or(false);
        let has_module = as_unit.as_ref().and_then(|p| p.module.clone());
        if has_module.is_some() {
            eprintln!("error: `module` declarations live in files, not the repl");
            continue;
        }
        if has_items {
            let prog = as_unit.unwrap();
            if prog.funs.iter().any(|f| f.name == "main") {
                eprintln!("error: the repl drives `main` itself; define other functions");
                continue;
            }
            if !prog.imports.is_empty() {
                eprintln!("error: one thing per entry (imports go on their own line)");
                continue;
            }
            // Tentatively replace same-named definitions, roll back on failure.
            let saved_len = session.items.len();
            let saved: Vec<(String, String, String)> = session
                .items
                .iter()
                .map(|it| (it.kind.to_string(), it.name.clone(), it.text.clone()))
                .collect();
            for f in &prog.funs {
                session
                    .items
                    .retain(|it| !(it.kind == "fun" && it.name == f.name));
                session.items.push(ReplItem {
                    kind: "fun",
                    name: f.name.clone(),
                    text: slice_of(&entry, f.span.start, f.span.end),
                });
            }
            for d in &prog.structs {
                session
                    .items
                    .retain(|it| !(it.kind == "struct" && it.name == d.name));
                session.items.push(ReplItem {
                    kind: "struct",
                    name: d.name.clone(),
                    text: slice_of(&entry, d.span.start, d.span.end),
                });
            }
            for d in &prog.enums {
                session
                    .items
                    .retain(|it| !(it.kind == "enum" && it.name == d.name));
                session.items.push(ReplItem {
                    kind: "enum",
                    name: d.name.clone(),
                    text: slice_of(&entry, d.span.start, d.span.end),
                });
            }
            let text = session.render(None, false);
            if std::fs::write(&session_path, &text).is_err() {
                eprintln!("error: cannot write session file");
                session.items.truncate(saved_len);
                continue;
            }
            match pipeline::front_end_file(&session_path) {
                Ok(_) => {
                    if interactive {
                        println!("ok");
                    }
                }
                Err(fd) => {
                    eprintln!("{}", fd.render());
                    session.items.clear();
                    for (kind, name, text) in saved {
                        let kind = match kind.as_str() {
                            "fun" => "fun",
                            "struct" => "struct",
                            _ => "enum",
                        };
                        session.items.push(ReplItem { kind, name, text });
                    }
                }
            }
            let _ = std::fs::remove_file(&session_path);
            continue;
        }
        // Import-only entry: persist verbatim (deduplicated).
        if let Some(prog) = as_unit {
            if !prog.imports.is_empty() {
                if !session.imports.contains(&trimmed) {
                    session.imports.push(trimmed.clone());
                }
                let text = session.render(None, false);
                if std::fs::write(&session_path, &text).is_err() {
                    eprintln!("error: cannot write session file");
                    session.imports.retain(|i| i != &trimmed);
                    continue;
                }
                match pipeline::front_end_file(&session_path) {
                    Ok(_) => {
                        if interactive {
                            println!("ok");
                        }
                    }
                    Err(fd) => {
                        eprintln!("{}", fd.render());
                        session.imports.retain(|i| i != &trimmed);
                    }
                }
                let _ = std::fs::remove_file(&session_path);
                continue;
            }
        }
        // Snippet entry: must parse wrapped in a function body.
        let wrapped = format!("fun __rpl() {{\n{}\n}}\n", entry);
        let wprobe = Source::new("<repl>".to_string(), wrapped);
        if let Err(ds) = pipeline::parse_unit(&wprobe) {
            // Item-looking input gets unit errors, else expression errors.
            let first = entry.trim_start();
            let itemy = [
                "fun", "struct", "enum", "import", "module", "pub", "impl", "trait", "type",
                "const", "static",
            ]
            .iter()
            .any(|k: &&str| first.starts_with(*k));
            if itemy {
                match pipeline::parse_unit(&probe) {
                    Ok(_) => eprintln!("error: entry defines nothing usable"),
                    Err(es) => {
                        for d in es {
                            eprintln!("{}", d.render(&probe));
                        }
                    }
                }
            } else {
                for d in ds {
                    eprintln!("{}", d.render(&wprobe));
                }
            }
            continue;
        }
        // Check + run (failed snippets never persist: nothing was added).
        // Bare expressions echo their value; when the echo form does not
        // compile (e.g. Unit-valued calls), retry as a plain snippet.
        session.counter += 1;
        let echo = pipeline::is_bare_expr(&entry);
        let text = session.render(Some(&entry), echo);
        if std::fs::write(&session_path, &text).is_err() {
            eprintln!("error: cannot write session file");
            continue;
        }
        let exe = match build_exe(
            &session_file,
            &BuildOpts {
                quiet: true,
                frozen: false,
                profile: "release".to_string(),
                lto: false,
            },
        ) {
            Ok(e) => e,
            Err(_) if echo => {
                let text = session.render(Some(&entry), false);
                if std::fs::write(&session_path, &text).is_err() {
                    eprintln!("error: cannot write session file");
                    continue;
                }
                match build_exe(
                    &session_file,
                    &BuildOpts {
                        quiet: false,
                        frozen: false,
                        profile: "release".to_string(),
                        lto: false,
                    },
                ) {
                    Ok(e) => e,
                    Err(_) => {
                        let _ = std::fs::remove_file(&session_path);
                        continue;
                    }
                }
            }
            Err(_) => {
                let _ = std::fs::remove_file(&session_path);
                continue;
            }
        };
        match Command::new(&exe).status() {
            Ok(st) => {
                if !st.success() {
                    eprintln!("exit {}", st.code().unwrap_or(1));
                }
            }
            Err(e) => eprintln!("error: cannot execute: {}", e),
        }
        let _ = std::fs::remove_file(&session_path);
    }
    0
}
