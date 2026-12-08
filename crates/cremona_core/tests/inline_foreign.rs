use cremona_core::codegen::lower_bundle;
use cremona_core::foreign::konan_target_for;
use cremona_core::manifest;
use cremona_core::pipeline;
use cremona_core::source::Source;

fn src(text: &str) -> Source {
    Source::new("<test>".to_string(), text.to_string())
}

fn check_codes(text: &str) -> Vec<&'static str> {
    match pipeline::front_end(&src(text)) {
        Ok(_) => vec![],
        Err(ds) => ds.iter().map(|d| d.code).collect(),
    }
}

#[test]
fn contextual_keywords_remain_valid_identifiers() {
    let text = r#"
fun main() {
    var asm: Int64 = 1
    var rust: Int64 = 2
    var kotlin: Int64 = 3
    println(asm + rust + kotlin)
}
"#;
    assert!(pipeline::front_end(&src(text)).is_ok());
}

#[test]
fn lexer_foreign_body_handles_raw_strings_lifetimes_and_comments() {
    let text = r##"
unsafe rust {
    // comment with }
    /* nested /* } */ comment */
    fn helper<'a>(s: &'a str) -> &'a str {
        let brace = '}';
        let raw = r#"{ not a close }"#;
        let _ = (brace, raw);
        s
    }
}

unsafe kotlin {
    /* nested /* } */ */
    fun ktHelper(): String {
        var raw = """
            { not a close }
        """.trimIndent()
        return raw
    }
}

fun main() {
    var a: Int64 = unsafe rust(x: Int64 = 41) -> Int64 {
        x + 1
    }
    var b: Int64 = unsafe kotlin(y: Int64 = 10) -> Int64 {
        y * 2
    }
    println(a + b)
}
"##;
    let checked = pipeline::front_end(&src(text)).expect("front_end");
    let bundle = lower_bundle(&checked).expect("lower_bundle");
    assert!(bundle.rust_source.is_some());
    assert!(bundle.kotlin_source.is_some());
}

#[test]
fn unsafe_block_and_inline_asm_check_and_codegen() {
    let text = r#"
fun main() {
    var acc: Write<Int64> = 10
    var delta: Int64 = 5
    unsafe {
        unsafe asm(
            "add {0}, {1}",
            inout(reg) acc,
            in(reg) delta,
            options(pure, nomem, nostack),
        )
    }
    println(acc)
}
"#;
    let checked = pipeline::front_end(&src(text)).expect("front_end");
    let bundle = lower_bundle(&checked).expect("lower_bundle");
    assert!(bundle.has_inline_asm);
    assert!(bundle.c_source.contains("__asm__"));
    assert!(bundle.c_source.contains(".intel_syntax noprefix"));
    assert!(bundle.c_source.contains("add %0, %1"));
}

#[test]
fn inline_asm_rejects_immutable_val_and_borrowed_var() {
    let imm = r#"
fun main() {
    var x: Int64 = 1
    unsafe asm("nop", out(reg) x)
}
"#;
    assert!(check_codes(imm).contains(&"E0205"));

    let borrowed = r#"
fun main() {
    var x: Write<Int64> = 1
    var r: &Int64 = &x
    unsafe asm("nop", out(reg) x)
    println(*r)
}
"#;
    assert!(check_codes(borrowed).contains(&"E0302"));

    let empty = r#"
fun main() {
    unsafe asm()
}
"#;
    assert!(check_codes(empty).contains(&"E0802"));
}

#[test]
fn inline_foreign_abi_and_diagnostics() {
    let ok = r#"
unsafe rust {
    fn double_len(s: &str) -> i64 { (s.len() as i64) * 2 }
}

fun main() {
    var s: String = "cremona"
    var n: Int64 = unsafe rust(msg: &String = &s) -> Int64 {
        double_len(msg)
    }
    var k: Int64 = unsafe kotlin(msg: &String = &s, bias: Int64 = 3) -> Int64 {
        msg.length.toLong() + bias
    }
    println(n + k)
}
"#;
    let checked = pipeline::front_end(&src(ok)).expect("front_end");
    let bundle = lower_bundle(&checked).expect("lower_bundle");

    let rs = bundle.rust_source.expect("rust_source");
    assert!(rs.contains("pub extern \"C\" fn __cremona_inline_rs_0"));
    assert!(rs.contains("std::panic::catch_unwind"));
    assert!(rs.contains("from_utf8_unchecked"));
    assert!(bundle.c_source.contains("extern int64_t __cremona_inline_rs_0"));

    // Verify generated inline Rust compiles cleanly with real rustc.
    if let Some(rustc) = cremona_core::codegen::find_program("rustc") {
        let tmp = std::env::temp_dir().join(format!("cremona_inline_rs_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let rs_path = tmp.join("inline_test.rs");
        std::fs::write(&rs_path, &rs).expect("write rs");
        let out = std::process::Command::new(rustc)
            .args([
                "--edition=2021",
                "--crate-type=staticlib",
                "--emit=metadata",
                "--out-dir",
            ])
            .arg(&tmp)
            .arg(&rs_path)
            .output()
            .expect("run rustc");
        assert!(
            out.status.success(),
            "rustc failed on generated inline Rust:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    let kt = bundle.kotlin_source.expect("kotlin_source");
    assert!(kt.contains("@CName(\"cremona_inline_kt_1\")"));
    assert!(kt.contains("ExperimentalForeignApi"));
    assert!(kt.contains("readBytes(msg_len.toInt()).decodeToString()"));
    assert!(kt.contains("exitProcess(134)"));
    assert!(bundle.c_source.contains("extern int64_t cremona_inline_kt_1"));

    // Unsupported ABI return type
    let bad_ret = r#"
fun main() {
    var s: String = unsafe rust() -> String { "hi".to_string() }
    println(s)
}
"#;
    assert!(check_codes(bad_ret).contains(&"E0803"));

    // Duplicate capture name
    let dup = r#"
fun main() {
    var x: Int64 = unsafe rust(a: Int64 = 1, a: Int64 = 2) -> Int64 { a }
    println(x)
}
"#;
    assert!(check_codes(dup).contains(&"E0102"));

    // `unsafe fun` and `extern` remain rejected
    assert!(check_codes("unsafe fun f() {}\nfun main() {}").contains(&"E0800"));
    assert!(check_codes("extern fun f()\nfun main() {}").contains(&"E0800"));
}

#[test]
fn manifest_capabilities_and_konan_targets() {
    let m = manifest::parse(
        r#"
[package]
name = "demo"
version = "0.1.0"

[capabilities]
inline_asm = true
inline_rust = true
inline_kotlin = true
"#,
    )
    .expect("manifest");
    assert!(m.allow_inline_asm);
    assert!(m.allow_inline_rust);
    assert!(m.allow_inline_kotlin);

    assert_eq!(konan_target_for("x86_64-unknown-linux-gnu"), Some("linux_x64"));
    assert_eq!(konan_target_for("aarch64-unknown-linux-gnu"), Some("linux_arm64"));
    assert_eq!(konan_target_for("aarch64-apple-darwin"), Some("macos_arm64"));
    assert_eq!(konan_target_for("x86_64-pc-windows-gnu"), Some("mingw_x64"));
}
