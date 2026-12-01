use std::path::{Path, PathBuf};
use std::process::Command;

use crate::ast::{ForeignItem, ForeignLang, Ty};
use crate::codegen::find_program;
use crate::sha256;

/// Output of lowering a checked Cremona program: always includes C11 source,
/// plus optional aggregated inline Rust and Kotlin/Native sources.
#[derive(Debug, Clone)]
pub struct CodegenBundle {
    pub c_source: String,
    pub rust_source: Option<String>,
    pub kotlin_source: Option<String>,
    pub has_inline_asm: bool,
}

/// Extra static archives and linker flags produced by compiling inline foreign units.
#[derive(Debug, Clone, Default)]
pub struct LinkExtra {
    pub archives: Vec<PathBuf>,
    pub link_args: Vec<String>,
}

/// One inline Rust/Kotlin expression site collected during C11 lowering.
#[derive(Debug, Clone)]
pub struct ForeignCallSite {
    pub symbol: String,
    pub lang: ForeignLang,
    pub params: Vec<(String, Ty)>,
    pub ret: Ty,
    pub body: String,
}

fn c_param_type(ty: &Ty) -> &'static str {
    match ty {
        Ty::Int32 => "int32_t",
        Ty::Int64 => "int64_t",
        Ty::Float64 => "double",
        Ty::Bool => "int",
        Ty::Reference { inner, .. } if matches!(inner.as_ref(), Ty::Str) => "const uint8_t *",
        _ => "int64_t",
    }
}

fn c_ret_type(ty: &Ty) -> &'static str {
    match ty {
        Ty::Int32 => "int32_t",
        Ty::Int64 => "int64_t",
        Ty::Float64 => "double",
        Ty::Bool => "int",
        Ty::Unit => "void",
        _ => "void",
    }
}

/// Emit C `extern` prototypes for all inline Rust and Kotlin wrapper functions.
pub fn emit_c_prototypes(sites: &[ForeignCallSite], out: &mut String) {
    for site in sites {
        let mut params = vec![];
        for (name, ty) in &site.params {
            if matches!(ty, Ty::Reference { inner, .. } if matches!(inner.as_ref(), Ty::Str)) {
                params.push(format!("const uint8_t *{}_ptr", name));
                params.push(format!("int64_t {}_len", name));
            } else {
                params.push(format!("{} {}", c_param_type(ty), name));
            }
        }
        let plist = if params.is_empty() {
            "void".to_string()
        } else {
            params.join(", ")
        };
        out.push_str(&format!(
            "extern {} {}({});\n",
            c_ret_type(&site.ret),
            site.symbol,
            plist
        ));
    }
}

fn rust_abi_param(ty: &Ty) -> &'static str {
    match ty {
        Ty::Int32 => "i32",
        Ty::Int64 => "i64",
        Ty::Float64 => "f64",
        Ty::Bool => "i32",
        _ => "i64",
    }
}

fn rust_abi_ret(ty: &Ty) -> &'static str {
    match ty {
        Ty::Int32 => "i32",
        Ty::Int64 => "i64",
        Ty::Float64 => "f64",
        Ty::Bool => "i32",
        Ty::Unit => "()",
        _ => "()",
    }
}

/// Emit one aggregated Rust compilation unit for all `unsafe rust` items and expressions.
pub fn emit_rust_unit(items: &[ForeignItem], sites: &[ForeignCallSite]) -> Option<String> {
    let rust_items: Vec<&ForeignItem> = items
        .iter()
        .filter(|i| i.lang == ForeignLang::Rust)
        .collect();
    let rust_sites: Vec<&ForeignCallSite> = sites
        .iter()
        .filter(|s| s.lang == ForeignLang::Rust)
        .collect();
    if rust_items.is_empty() && rust_sites.is_empty() {
        return None;
    }

    let mut out = String::from(
        "#![allow(unused_variables, dead_code, non_snake_case, unused_imports)]\n\n",
    );
    for item in rust_items {
        out.push_str(&item.body);
        out.push_str("\n\n");
    }
    for site in rust_sites {
        let mut abi_params = vec![];
        let mut conversions = vec![];
        for (name, ty) in &site.params {
            if matches!(ty, Ty::Reference { inner, .. } if matches!(inner.as_ref(), Ty::Str)) {
                abi_params.push(format!("{}_ptr: *const u8", name));
                abi_params.push(format!("{}_len: i64", name));
                conversions.push(format!(
                    "    let {name}: &str = if {name}_ptr.is_null() || {name}_len <= 0 {{ \"\" }} else {{ unsafe {{ std::str::from_utf8_unchecked(std::slice::from_raw_parts({name}_ptr, {name}_len as usize)) }} }};",
                    name = name
                ));
            } else if *ty == Ty::Bool {
                abi_params.push(format!("{}: i32", name));
                conversions.push(format!("    let {name}: bool = {name} != 0;", name = name));
            } else {
                abi_params.push(format!("{}: {}", name, rust_abi_param(ty)));
            }
        }
        let ret_ty = rust_abi_ret(&site.ret);
        out.push_str(&format!(
            "#[no_mangle]\npub extern \"C\" fn {}({}) -> {} {{\n",
            site.symbol,
            abi_params.join(", "),
            ret_ty
        ));
        for conv in conversions {
            out.push_str(&conv);
            out.push('\n');
        }
        out.push_str("    let __res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {\n");
        for line in site.body.lines() {
            out.push_str("        ");
            out.push_str(line);
            out.push('\n');
        }
        out.push_str("    }));\n");
        out.push_str("    match __res {\n");
        if site.ret == Ty::Bool {
            out.push_str("        Ok(v) => if v { 1 } else { 0 },\n");
        } else {
            out.push_str("        Ok(v) => v,\n");
        }
        out.push_str("        Err(_) => std::process::abort(),\n");
        out.push_str("    }\n}\n\n");
    }
    Some(out)
}

fn kt_abi_param(ty: &Ty) -> &'static str {
    match ty {
        Ty::Int32 => "Int",
        Ty::Int64 => "Long",
        Ty::Float64 => "Double",
        Ty::Bool => "Int",
        _ => "Long",
    }
}

fn kt_abi_ret(ty: &Ty) -> &'static str {
    match ty {
        Ty::Int32 => "Int",
        Ty::Int64 => "Long",
        Ty::Float64 => "Double",
        Ty::Bool => "Int",
        Ty::Unit => "Unit",
        _ => "Unit",
    }
}

/// Emit one aggregated Kotlin/Native compilation unit for all `unsafe kotlin` items and expressions.
pub fn emit_kotlin_unit(items: &[ForeignItem], sites: &[ForeignCallSite]) -> Option<String> {
    let kt_items: Vec<&ForeignItem> = items
        .iter()
        .filter(|i| i.lang == ForeignLang::Kotlin)
        .collect();
    let kt_sites: Vec<&ForeignCallSite> = sites
        .iter()
        .filter(|s| s.lang == ForeignLang::Kotlin)
        .collect();
    if kt_items.is_empty() && kt_sites.is_empty() {
        return None;
    }

    let mut out = String::from(
        "@file:OptIn(kotlinx.cinterop.ExperimentalForeignApi::class, kotlin.experimental.ExperimentalNativeApi::class)\n\nimport kotlinx.cinterop.*\nimport kotlin.native.CName\n\n",
    );
    for item in kt_items {
        out.push_str(&item.body);
        out.push_str("\n\n");
    }
    for site in kt_sites {
        let mut abi_params = vec![];
        let mut conversions = vec![];
        for (name, ty) in &site.params {
            if matches!(ty, Ty::Reference { inner, .. } if matches!(inner.as_ref(), Ty::Str)) {
                abi_params.push(format!("{}_ptr: CPointer<ByteVar>?", name));
                abi_params.push(format!("{}_len: Long", name));
                conversions.push(format!(
                    "    val {name}: String = if ({name}_ptr == null || {name}_len <= 0L) \"\" else {name}_ptr.readBytes({name}_len.toInt()).decodeToString()",
                    name = name
                ));
            } else if *ty == Ty::Bool {
                abi_params.push(format!("{}_raw: Int", name));
                conversions.push(format!("    val {name}: Boolean = {name}_raw != 0", name = name));
            } else {
                abi_params.push(format!("{}: {}", name, kt_abi_param(ty)));
            }
        }
        let ret_ty = kt_abi_ret(&site.ret);
        out.push_str(&format!(
            "@CName(\"{sym}\")\nfun {sym}({params}): {ret} {{\n",
            sym = site.symbol,
            params = abi_params.join(", "),
            ret = ret_ty
        ));
        for conv in conversions {
            out.push_str(&conv);
            out.push('\n');
        }
        out.push_str("    return try {\n");
        if site.ret == Ty::Bool {
            out.push_str("        val __kt_res: Boolean = run {\n");
            for line in site.body.lines() {
                out.push_str("            ");
                out.push_str(line);
                out.push('\n');
            }
            out.push_str("        }\n        if (__kt_res) 1 else 0\n");
        } else {
            out.push_str("        run {\n");
            for line in site.body.lines() {
                out.push_str("            ");
                out.push_str(line);
                out.push('\n');
            }
            out.push_str("        }\n");
        }
        out.push_str("    } catch (_: Throwable) {\n        kotlin.system.exitProcess(134)\n    }\n}\n\n");
    }
    Some(out)
}

/// Map a Rust/C target triple to a Kotlin/Native `-target` name.
pub fn konan_target_for(triple: &str) -> Option<&'static str> {
    match triple {
        "x86_64-unknown-linux-gnu" => Some("linux_x64"),
        "aarch64-unknown-linux-gnu" => Some("linux_arm64"),
        "x86_64-apple-darwin" => Some("macos_x64"),
        "aarch64-apple-darwin" => Some("macos_arm64"),
        "x86_64-pc-windows-gnu" => Some("mingw_x64"),
        _ => None,
    }
}

fn resolve_tool(env_var: &str, candidates: &[&str]) -> Option<PathBuf> {
    if let Ok(p) = std::env::var(env_var) {
        let pb = PathBuf::from(&p);
        if pb.is_file() {
            return Some(pb);
        }
        if let Some(found) = find_program(&p) {
            return Some(found);
        }
    }
    for cand in candidates {
        if let Some(found) = find_program(cand) {
            return Some(found);
        }
    }
    None
}

/// Compile an aggregated inline Rust file into a cached static library (`.a`).
pub fn compile_rust_staticlib(
    rs_file: &Path,
    cache_dir: &Path,
    profile: &str,
    target: Option<&str>,
) -> Result<LinkExtra, String> {
    let rustc = resolve_tool("CREMONA_RUSTC", &["rustc"])
        .ok_or_else(|| "no Rust compiler found for `unsafe rust` (set CREMONA_RUSTC or install rustc)".to_string())?;
    let ver = Command::new(&rustc)
        .arg("-vV")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let src = std::fs::read(rs_file)
        .map_err(|e| format!("cannot read `{}`: {}", rs_file.display(), e))?;

    let mut key_buf = Vec::new();
    key_buf.extend_from_slice(&src);
    key_buf.push(0);
    key_buf.extend_from_slice(ver.as_bytes());
    key_buf.push(0);
    key_buf.extend_from_slice(profile.as_bytes());
    key_buf.push(0);
    key_buf.extend_from_slice(target.unwrap_or("").as_bytes());
    let key = sha256::hex(&key_buf);

    std::fs::create_dir_all(cache_dir)
        .map_err(|e| format!("cannot create `{}`: {}", cache_dir.display(), e))?;
    let archive = cache_dir.join(format!("libcremona_rs_{}.a", &key[..16]));
    if !archive.is_file() {
        let mut cmd = Command::new(&rustc);
        cmd.arg("--edition=2021")
            .arg("--crate-name=cremona_inline_rust")
            .arg("--crate-type=staticlib")
            .arg("-C")
            .arg(if profile == "dev" {
                "opt-level=0"
            } else {
                "opt-level=2"
            });
        if profile == "dev" {
            cmd.arg("-C").arg("debuginfo=2");
        }
        if let Some(t) = target {
            cmd.arg(format!("--target={}", t));
        }
        cmd.arg("-o").arg(&archive).arg(rs_file);
        let out = cmd
            .output()
            .map_err(|e| format!("failed to run rustc: {}", e))?;
        if !out.status.success() {
            return Err(format!(
                "inline Rust compilation failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }
    Ok(LinkExtra {
        archives: vec![archive],
        link_args: vec!["-lpthread".to_string(), "-ldl".to_string()],
    })
}

/// Compile an aggregated inline Kotlin/Native file into a cached static library (`.a`),
/// producing native machine code with zero JVM at runtime.
pub fn compile_kotlin_native_staticlib(
    kt_file: &Path,
    cache_dir: &Path,
    profile: &str,
    target: Option<&str>,
) -> Result<LinkExtra, String> {
    let kotlinc = resolve_tool("CREMONA_KOTLINC_NATIVE", &["kotlinc-native", "konanc"]).ok_or_else(
        || {
            "no Kotlin/Native compiler found for `unsafe kotlin` (set CREMONA_KOTLINC_NATIVE or install kotlinc-native)"
                .to_string()
        },
    )?;
    let ver = Command::new(&kotlinc)
        .arg("-version")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let src = std::fs::read(kt_file)
        .map_err(|e| format!("cannot read `{}`: {}", kt_file.display(), e))?;

    let mut key_buf = Vec::new();
    key_buf.extend_from_slice(&src);
    key_buf.push(0);
    key_buf.extend_from_slice(ver.as_bytes());
    key_buf.push(0);
    key_buf.extend_from_slice(profile.as_bytes());
    key_buf.push(0);
    key_buf.extend_from_slice(target.unwrap_or("").as_bytes());
    let key = sha256::hex(&key_buf);

    std::fs::create_dir_all(cache_dir)
        .map_err(|e| format!("cannot create `{}`: {}", cache_dir.display(), e))?;
    let stem = format!("cremona_kt_{}", &key[..16]);
    let prefix = cache_dir.join(&stem);
    let expected_lib = cache_dir.join(format!("lib{}.a", stem));
    let alt_lib = cache_dir.join(format!("{}.a", stem));

    let archive = if expected_lib.is_file() {
        expected_lib
    } else if alt_lib.is_file() {
        alt_lib
    } else {
        let mut cmd = Command::new(&kotlinc);
        cmd.arg("-produce").arg("static");
        if profile == "dev" {
            cmd.arg("-g");
        } else {
            cmd.arg("-opt");
        }
        if let Some(t) = target {
            let kt_target = konan_target_for(t).ok_or_else(|| {
                format!("unsupported Kotlin/Native target for triple `{}`", t)
            })?;
            cmd.arg("-target").arg(kt_target);
        }
        cmd.arg("-o").arg(&prefix).arg(kt_file);
        let out = cmd
            .output()
            .map_err(|e| format!("failed to run kotlinc-native: {}", e))?;
        if !out.status.success() {
            return Err(format!(
                "inline Kotlin/Native compilation failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        if expected_lib.is_file() {
            expected_lib
        } else if alt_lib.is_file() {
            alt_lib
        } else {
            return Err(format!(
                "kotlinc-native succeeded but static archive was not found at `{}`",
                expected_lib.display()
            ));
        }
    };

    let cpp_lib = if cfg!(target_os = "macos") {
        "-lc++"
    } else {
        "-lstdc++"
    };
    Ok(LinkExtra {
        archives: vec![archive],
        link_args: vec![
            cpp_lib.to_string(),
            "-lpthread".to_string(),
            "-ldl".to_string(),
            "-lm".to_string(),
        ],
    })
}
