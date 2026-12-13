use std::collections::HashMap;

use crate::ast::*;
use crate::diag::Diagnostic;
use crate::source::Span;
use crate::units::Dim;

/// `--hermetic` is a compile-time policy gate: no subprocesses, environment
/// reads, file I/O, or cwd disclosure. It is still not an OS sandbox.
pub(crate) fn wasm_target() -> bool {
    static WASM: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WASM.get_or_init(|| {
        std::env::var("CREMONA_TARGET").is_ok_and(|t| t.starts_with("wasm32"))
    })
}

/// wasm32-wasip2: WASI preview2 components have sockets (via
/// wasi:sockets), unlike preview1. Net builtins are allowed there;
/// everything else gated for p1 stays gated.
pub(crate) fn wasip2_target() -> bool {
    std::env::var("CREMONA_TARGET").is_ok_and(|t| t == "wasm32-wasip2")
}

pub(crate) fn hermetic() -> bool {
    std::env::var("CREMONA_HERMETIC").is_ok_and(|v| v != "0" && !v.is_empty())
}

/// Symbol info for a local binding.
#[derive(Debug, Clone)]
struct Local {
    ty: Ty,
    mutable: bool,
    dim: Dim,
    /// Function parameters keep explicit permissions (boundary
    /// inference only upgrades plain locals on assignment).
    is_param: bool,
    /// Declared without any annotation: assignment may infer `Write`.
    /// Explicitly annotated bindings (incl. `Read<>`) never upgrade.
    inferred_perm: bool,
}

/// How a statement exits: normally, or by diverging control flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    Normal,
    Return,
    Break,
    Continue,
}

impl Flow {
    fn diverged(self) -> bool {
        !matches!(self, Flow::Normal)
    }
}

/// Innermost enclosing loop while checking a body.
struct LoopCtx {
    /// `true` for `loop` used as a value (may carry `break v`).
    is_expr: bool,
    /// Value types carried by `break v` (must all agree).
    breaks: Vec<Ty>,
    /// A plain (valueless) `break` was seen in this loop.
    plain_break: bool,
}

/// One resolved `global` item visible to codegen.
#[derive(Debug, Clone)]
pub struct GlobalInfo {
    pub ty: Ty,
    pub mutable: bool,
}

/// Typechecked program: AST + type of every Expr/Stmt/Block/Fun node.
pub struct Checked {
    pub program: Program,
    /// NodeId -> resolved type (expressions, blocks, statements-as-unit).
    pub types: HashMap<NodeId, Ty>,
    /// FunDecl id -> (param types, ret)
    pub sigs: HashMap<NodeId, (Vec<Ty>, Ty)>,
    /// Inferred per-function effect grades (io/net/alloc), fixpoint
    /// over the call graph. See `Effects`.
    pub fn_effects: HashMap<NodeId, Effects>,
    /// Functions by (qualified name, arity) for call resolution
    /// (arity overloads share a name; same-arity type overloads live in
    /// `fun_overloads`; diagnostics list known arities).
    pub fun_names: HashMap<(String, usize), NodeId>,
    /// Resolved struct definitions by name.
    pub structs: HashMap<String, StructDef>,
    /// Resolved enum definitions by name.
    pub enums: HashMap<String, EnumDef>,
    /// Resolved `global` items by unqualified name (entry module only).
    pub globals: HashMap<String, GlobalInfo>,
    /// Builtin generic instantiations by mangled key: (base, arg types).
    /// Only Option/Result resolve in Phase D (`Vec` waits for Phase F).
    pub generic_insts: HashMap<String, (String, Vec<Ty>)>,
    /// NodeId -> resolved dimension (units of measure; absent =
    /// dimensionless). Populated alongside `types`.
    pub dims: HashMap<NodeId, Dim>,
    /// FunDecl id -> parameter dimensions in order (for call conversion).
    pub param_dims: HashMap<NodeId, Vec<Dim>>,
    /// Import aliases: (importing module, local name) -> (target module,
    /// target name). Empty in single-source mode.
    pub aliases: HashMap<(String, String), (String, String)>,
    /// Non-fatal warnings (rendered on success; never fail the build).
    pub warnings: Vec<Diagnostic>,
    /// Sources by load order (entry first) for warning rendering.
    /// Single-source mode holds the one source.
    pub files: Vec<crate::source::Source>,
    /// Resolved manifest deps (name, version) for `cremona.lock`.
    pub dep_locks: Vec<(String, String)>,
    /// Import edges (importer display, target display) for `cremona tree`.
    pub edges: Vec<(String, String)>,
    /// Composite instantiations printed via `println` (keys into
    /// `generic_insts`); codegen emits format helpers exactly for these.
    pub print_insts: std::collections::HashSet<String>,
    /// Element type names (`Ty::name`) with an `is_in` call: gates the
    /// membership kernel per element type (mirrors `print_insts`).
    pub is_in_insts: std::collections::HashSet<String>,
    /// Stage-1 functionals: (kind, arg types) kernels for `map`/`filter`/
    /// `fold`/`split_apply` over named functions; codegen emits one C
    /// kernel per entry (deduped).
    pub fun_kernels: Vec<(String, Vec<Ty>)>,
    /// NodeId -> (resolved capture types, resolved return type) for `InlineForeign`.
    pub foreign_sigs: HashMap<NodeId, (Vec<Ty>, Ty)>,
    /// Phase 8.2 `foreign "C"` declarations.
    pub foreign_decls: Vec<ForeignDecl>,
    /// Every `unsafe` construct found in the program (filled by the pipeline
    /// so the CLI audit and `--deny-unsafe` share one traversal).
    pub unsafe_sites: Vec<crate::audit::UnsafeSite>,
    /// Declared allocation regions (name -> byte capacity).
    pub regions: HashMap<String, usize>,
}

/// Structural Copy analysis: an ADT is Copy iff all its fields/payloads are.
/// Whether a type contains poison from an already-reported error.
/// Diagnostic sites check this first and stay silent instead of
/// emitting follow-on (cascade) errors; the poison itself renders as
/// `<error>` only if a guard is ever missed (backstop, never committed).
fn is_foreign_abi_param_ty(ty: &Ty) -> bool {
    match ty {
        Ty::Int32 | Ty::Int64 | Ty::Float64 | Ty::Bool => true,
        Ty::Reference {
            mutable: false,
            inner,
            ..
        } => matches!(inner.as_ref(), Ty::Str),
        _ => false,
    }
}

fn is_foreign_abi_ret_ty(ty: &Ty) -> bool {
    matches!(
        ty,
        Ty::Int32 | Ty::Int64 | Ty::Float64 | Ty::Bool | Ty::Unit
    )
}

/// Phase 7: portable SIMD value types.
pub fn is_simd(ty: &Ty) -> bool {
    matches!(ty, Ty::Generic { base, args } if args.is_empty() && (base == "F64x4" || base == "I32x8"))
}

pub fn ty_has_error(ty: &Ty) -> bool {
    match ty {
        Ty::Error => true,
        Ty::Generic { args, .. } => args.iter().any(ty_has_error),
        Ty::Reference { inner, .. } | Ty::Pointer { inner } => ty_has_error(inner),
        _ => false,
    }
}
/// (No recursive types exist in 0.1.0, so this always terminates.)
/// Inferred per-function effect grades (S7): concrete sets computed
/// bottom-up; `noalloc` is checked absence of `alloc`, hermetic mode
/// rejects entry effects containing `io`/`net`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Effects {
    pub io: bool,
    pub net: bool,
    pub alloc: bool,
}

impl Effects {
    fn union(&mut self, o: Effects) {
        self.io |= o.io;
        self.net |= o.net;
        self.alloc |= o.alloc;
    }
    fn any_io_net(self) -> bool {
        self.io || self.net
    }
}

/// Direct effects of a builtin call by name (user calls propagate
/// through the call graph instead).
fn builtin_effects(name: &str) -> Effects {
    let io_alloc = Effects { io: true, net: false, alloc: true };
    let net_alloc = Effects { io: false, net: true, alloc: true };
    let alloc = Effects { io: false, net: false, alloc: true };
    match name {
        "read_file" | "read_file_limit" | "read_file_range" | "write_file"
        | "append_file" | "fs_exists" | "fs_is_dir" | "fs_is_file" | "fs_size"
        | "fs_mtime" | "fs_mkdir" | "fs_rmdir" | "fs_remove" | "fs_rename"
        | "fs_chdir" | "fs_list_dir" | "sys_open" | "sys_run" | "sys_capture"
        | "sys_getenv" | "sys_cwd" | "sys_sleep_ms" | "sqlite_open_db"
        | "sqlite_close_db" | "sqlite_exec_sql" | "sqlite_query_sql"
        | "sys_os_name" | "sys_os_arch" | "sys_cpu_count" | "sys_home_dir"
        | "sys_temp_dir" | "sys_now_unix" | "sys_monotonic_ns" => io_alloc,
        "net_tcp_connect" | "net_tcp_listen" | "net_tcp_accept"
        | "net_tcp_read" | "net_tcp_write" | "net_tcp_local_port"
        | "net_poll_read" | "net_close" | "tls_ssl_read" | "tls_ssl_write"
        | "tls_tcp_connect" | "tls_close" => net_alloc,
        "bytes_to_string" | "csv_rows" | "csv_bad_rows" | "json_rows"
        | "zlib_compress_bytes" | "zlib_uncompress_bytes" | "mat_identity"
        | "mat_zeros" | "mat_from_rows" | "sys_urandom_bytes" | "type_name" => alloc,
        _ => Effects::default(),
    }
}

/// Structs with a conventional `destroy(&self)` hook (see
/// PLAN-MEGA-CONCEPTS S5): move-only, destroyed at scope exit.
pub fn hooked_structs(funs: &[crate::ast::FunDecl]) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    for f in funs {
        if f.name == "destroy" && f.params.len() == 1 {
            if let Ty::Reference { inner, .. } = &f.params[0].ty {
                if let Ty::Struct(q) = inner.as_ref() {
                    out.insert(q.clone());
                }
            }
        }
    }
    out
}

pub fn is_copy_ty(
    ty: &Ty,
    structs: &HashMap<String, StructDef>,
    enums: &HashMap<String, EnumDef>,
    hooked: &std::collections::HashSet<String>,
) -> bool {
    match ty {
        Ty::Str | Ty::Named(_) => false,
        // `Vec` owns a heap buffer: copying the header would alias it.
        Ty::Generic { base, .. } if base == "Vec" => false,
        // `Bytes` owns its byte buffer.
        Ty::Generic { base, .. } if base == "Bytes" => false,
        // `FileHandle` owns an OS fd (stored fd+1; 0 is closed/moved).
        Ty::Generic { base, .. } if base == "FileHandle" => false,
        // `MappedFile` owns a mapping + fd.
        Ty::Generic { base, .. } if base == "MappedFile" => false,
        // `BytesView` is a non-owning pointer+len borrow view; Copy, no drop.
        Ty::Generic { base, .. } if base == "BytesView" => true,
        // `Arena` owns slot data + generation + liveness buffers.
        Ty::Generic { base, .. } if base == "Arena" => false,
        // `Idx` is a plain slot + generation handle: Copy.
        Ty::Generic { base, .. } if base == "Idx" => true,
        // Phase 7 SIMD: plain value structs, Copy.
        Ty::Generic { base, .. } if base == "F64x4" || base == "I32x8" => true,
        // `Mat` owns its data buffer (see layout in codegen).
        Ty::Generic { base, .. } if base == "Mat" => false,
        // `Factor` owns level/code buffers (see layout in codegen).
        Ty::Generic { base, .. } if base == "Factor" => false,
        // `StringIndex` owns key and bucket buffers (see layout in codegen).
        Ty::Generic { base, .. } if base == "StringIndex" => false,
        Ty::Generic { base, .. } if base == "Map" => false,
        // `ArrayD` and `Array<T, N>` own their data buffers (see layout in
        // codegen).
        Ty::Generic { base, .. } if base == "ArrayD" || array_rank(base).is_some() => false,
        // `BoundedString<N>` is an inline fixed buffer: Copy, no heap drop.
        Ty::Generic { base, .. } if bounded_str_cap(base).is_some() => true,
        // `BoundedVec<T, N>` is inline storage: Copy iff its element type is Copy.
        Ty::Generic { base, args } if bounded_vec_cap(base).is_some() => {
            args.first().map(|a| is_copy_ty(a, structs, enums, hooked)).unwrap_or(true)
        }
        // Shared references are Copy; exclusive ones move.
        Ty::Reference { mutable, .. } => !mutable,
        Ty::Generic { args, .. } => args.iter().all(|a| is_copy_ty(a, structs, enums, hooked)),
        Ty::Struct(n) => {
            if hooked.contains(n) {
                return false;
            }
            structs
                .get(n)
                .map(|d| d.fields.iter().all(|(_, t)| is_copy_ty(t, structs, enums, hooked)))
                .unwrap_or(true)
        }
        Ty::Enum(n) => enums
            .get(n)
            .map(|d| {
                d.variants
                    .iter()
                    .all(|(_, ts)| ts.iter().all(|t| is_copy_ty(t, structs, enums, hooked)))
            })
            .unwrap_or(true),
        _ => true,
    }
}

/// Hermetic entry diagnostic when the entry point's inferred
/// effects contain io/net (defense in depth behind the per-builtin
/// deny lists, which remain authoritative).
pub fn hermetic_entry_diag(checked: &Checked) -> Option<Diagnostic> {
    let main_fn = checked
        .program
        .funs
        .iter()
        .find(|f| f.name == "main" && f.module.is_empty())?;
    let eff = checked
        .fn_effects
        .get(&main_fn.id)
        .copied()
        .unwrap_or_default();
    if eff.any_io_net() {
        Some(
            Diagnostic::error(
                "E0401",
                main_fn.name_span,
                "hermetic runs deny io/net effects (inferred)",
            )
            .with_help("drop `--hermetic` or thread data through parameters"),
        )
    } else {
        None
    }
}

pub fn check(program: &Program) -> (Option<Checked>, Vec<Diagnostic>) {
    check_with_files(program, &HashMap::new())
}

/// Joint-program check over a loaded crate: `mod_files` maps owning modules
/// (`""` for the entry) to display paths for per-file diagnostics.
pub fn check_with_files(
    program: &Program,
    mod_files: &HashMap<String, String>,
) -> (Option<Checked>, Vec<Diagnostic>) {
    // Work on an owned clone so nominal types resolve in place; everything
    // downstream (ownership, codegen) then sees only concrete types.
    let mut prog = program.clone();
    let mut cx = Cx {
        errs: vec![],
        types: HashMap::new(),
        sigs: HashMap::new(),
        fun_names: HashMap::new(),
        fun_overloads: HashMap::new(),
        locals: vec![],
        loop_stack: vec![],
        fn_ret: Ty::Unit,
        fn_ret_dim: Dim::dimensionless(),
        fn_params: std::collections::HashSet::new(),
        expected: None,
        borrow_temp_ok: false,
        structs: HashMap::new(),
        enums: HashMap::new(),
        hooked: hooked_structs(&prog.funs),
        globals: HashMap::new(),
        generic_insts: HashMap::new(),
        fun_kernels: vec![],
        foreign_sigs: HashMap::new(),
        cur_module: String::new(),
        mode: prog.mode,
        cur_file: String::new(),
        mod_files: mod_files.clone(),
        aliases: HashMap::new(),
        warns: vec![],
        print_insts: std::collections::HashSet::new(),
        is_in_insts: std::collections::HashSet::new(),
        dims: HashMap::new(),
        param_dims: HashMap::new(),
        foreign_decls: prog.foreign_decls.clone(),
        regions: {
            let mut r = HashMap::new();
            r.insert("Arena".to_string(), 1024 * 1024);
            r.insert("Stack".to_string(), 0);
            r.insert("Heap".to_string(), 0);
            r
        },
        fun_noalloc: HashMap::new(),
        cur_noalloc: None,
        cur_effects: Effects::default(),
        cur_fn_id: None,
        fn_direct: HashMap::new(),
        fn_edges: HashMap::new(),
        gated_sites: HashMap::new(),
    };
    for reg in &program.regions {
        if cx.regions.contains_key(&reg.name) {
            cx.err(
                "E0401",
                reg.name_span,
                format!("duplicate allocation region `{}`", reg.name),
                None,
            );
        } else {
            cx.regions.insert(reg.name.clone(), reg.bytes);
        }
    }
    // Builtin `ShapeError` for Vec kernels (user redefinition is E0401).
    cx.structs.insert(
        "ShapeError".to_string(),
        StructDef {
            fields: vec![
                ("expected".to_string(), Ty::Int64),
                ("found".to_string(), Ty::Int64),
            ],
            is_tuple: false,
        },
    );
    // Register signatures first (forward calls allowed). Keys are
    // module-qualified (`m::f`; entry keeps plain `f`), so same-named
    // private functions coexist across modules.
    for f in &program.funs {
        cx.set_mod(&f.module.clone());
        if f.name == "main" && !f.module.is_empty() {
            cx.err(
                "E0401",
                f.name_span,
                "only the entry file may define `fun main()`",
                Some("rename this function or move it to the entry file".into()),
            );
            continue;
        }
        let q = crate::resolver::qname(&f.module, &f.name);
        let arity = f.params.len();
        let ptypes: Vec<Ty> = f.params.iter().map(|p| p.ty.clone()).collect();
        if let Some(prev) = cx.fun_names.get(&(q.clone(), arity)).copied() {
            // Same name + arity: identical signatures stay E0401; differing
            // parameter types form a static overload set (Julia-style
            // dispatch resolved at compile time, never at runtime).
            let same = cx
                .sigs
                .get(&prev)
                .map(|(eps, _)| *eps == ptypes)
                .unwrap_or(false);
            if same {
                cx.err(
                    "E0401",
                    f.name_span,
                    format!("duplicate function `{}` with {} argument(s)", f.name, arity),
                    Some("rename one of the functions".into()),
                );
                continue;
            }
            cx.fun_overloads
                .entry((q.clone(), arity))
                .or_insert_with(|| vec![prev])
                .push(f.id);
        } else {
            cx.fun_names.insert((q.clone(), arity), f.id);
        }
        cx.sigs.insert(
            f.id,
            (
                f.params.iter().map(|p| p.ty.clone()).collect(),
                f.ret.clone(),
            ),
        );
        cx.fun_noalloc.insert(f.id, f.noalloc);
    }
    // Rejected non-entry `main`s leave the joint program (downstream would
    // emit a second C `main` and check unchecked bodies).
    prog.funs
        .retain(|f| !(f.name == "main" && !f.module.is_empty()));
    cx.set_mod("");
    if program
        .funs
        .iter()
        .filter(|f| f.module.is_empty())
        .all(|f| f.name != "main")
    {
        // Entry point is required to *link* an executable, but analysis continues so
        // that all other diagnostics are still reported (harness matches expected codes).
        cx.err(
            "E0603",
            program.span,
            "missing program entry point `fun main()`",
            Some("add `fun main() { ... }`".into()),
        );
    }
    // Phase 1b: register ADT names (empty shells for recursion checks).
    cx.register_adts(&prog);
    // Phase 1c: bind imports to qualified targets (visibility checked here).
    cx.bind_imports(program);
    // Phase 2: resolve struct fields + enum payloads (rejects cycles).
    cx.resolve_adts(&mut prog);
    // Phase 3: resolve function signatures.
    cx.resolve_sigs(&mut prog);
    // Phase 3b: resolve globals (entry module only; Copy types).
    cx.resolve_globals(&mut prog);
    // Phase 4: check function bodies (non-entry `main`s were rejected at
    // registration; skipping keeps them out of the linked TU).
    for i in 0..prog.funs.len() {
        let f = prog.funs[i].clone();
        if f.name == "main" && !f.module.is_empty() {
            continue;
        }
        cx.check_fun(&f);
    }
    // Wasm gates are reachability-based: a gated builtin call only
    // errors when its enclosing function is reachable from `main`
    // (so importing std::sys/std::net for their portable parts works).
    if wasm_target() {
        let mut reachable: std::collections::HashSet<crate::ast::NodeId> =
            std::collections::HashSet::new();
        let mut stack: Vec<crate::ast::NodeId> = prog
            .funs
            .iter()
            .filter(|f| f.name == "main" && f.module.is_empty())
            .map(|f| f.id)
            .collect();
        while let Some(fid) = stack.pop() {
            if reachable.insert(fid) {
                if let Some(callees) = cx.fn_edges.get(&fid) {
                    stack.extend(callees.iter().copied());
                }
            }
        }
        let gated: Vec<(crate::ast::NodeId, Vec<(Span, String)>)> = cx
            .gated_sites
            .iter()
            .filter(|(fid, _)| reachable.contains(fid))
            .map(|(fid, sites)| (*fid, sites.clone()))
            .collect();
        let mod_of: HashMap<crate::ast::NodeId, String> =
            prog.funs.iter().map(|f| (f.id, f.module.clone())).collect();
        for (fid, sites) in gated {
            if let Some(m) = mod_of.get(&fid) {
                cx.set_mod(m);
            }
            let tgt = if wasip2_target() {
                "wasm32-wasip2"
            } else {
                "wasm32-wasi"
            };
            for (span, name) in sites {
                cx.err(
                    "E0801",
                    span,
                    format!("`{}` is not available on {}", name, tgt),
                    Some(
                        "wasm targets support pure compute + preopened files only"
                            .into(),
                    ),
                );
            }
        }
        cx.set_mod("");
    }
    if !cx.errs.is_empty() {
        return (None, cx.errs);
    }
    // Effect fixpoint: direct tags unioned along call edges until stable.
    let fn_effects = {
        let mut eff: HashMap<crate::ast::NodeId, Effects> = cx.fn_direct.clone();
        loop {
            let mut changed = false;
            let snapshot: Vec<(crate::ast::NodeId, Vec<crate::ast::NodeId>)> = cx
                .fn_edges
                .iter()
                .map(|(k, v)| (*k, v.clone()))
                .collect();
            for (fid, callees) in &snapshot {
                let mut e = eff.get(fid).copied().unwrap_or_default();
                for c in callees {
                    e.union(eff.get(c).copied().unwrap_or_default());
                }
                if eff.get(fid).copied().unwrap_or_default() != e {
                    eff.insert(*fid, e);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        eff
    };
    let sigs2 = cx.sigs.clone();
    let aliases2 = cx.aliases.clone();
    let names2 = cx.fun_names.clone();
    let structs2 = cx.structs.clone();
    let enums2 = cx.enums.clone();
    let insts2 = cx.generic_insts.clone();
    let pdims2 = cx.param_dims.clone();
    let foreign_decls = prog.foreign_decls.clone();
    (
        Some(Checked {
            program: prog,
            types: cx.types,
            sigs: sigs2,
            aliases: aliases2,
            fun_names: names2,
            structs: structs2,
            enums: enums2,
            globals: cx.globals,
            generic_insts: insts2,
            warnings: cx.warns,
            // Pipeline stamps owning sources after (sema never sees text).
            files: vec![],
            // Pipeline stamps resolved deps + import edges after.
            dep_locks: vec![],
            edges: vec![],
            print_insts: cx.print_insts,
            is_in_insts: cx.is_in_insts.clone(),
            fun_kernels: cx.fun_kernels,
            foreign_sigs: cx.foreign_sigs,
            foreign_decls,
            dims: cx.dims,
            param_dims: pdims2,
            unsafe_sites: vec![],
            regions: cx.regions,
            fn_effects,
        }),
        vec![],
    )
}

struct Cx {
    errs: Vec<Diagnostic>,
    types: HashMap<NodeId, Ty>,
    sigs: HashMap<NodeId, (Vec<Ty>, Ty)>,
    fun_names: HashMap<(String, usize), NodeId>,
    /// Static overload sets: every FunDecl id sharing (qualified name,
    /// arity), in declaration order. Single-candidate names resolve exactly
    /// as before; multi-candidate names score arg types at the call.
    fun_overloads: HashMap<(String, usize), Vec<NodeId>>,
    locals: Vec<HashMap<String, Local>>,
    loop_stack: Vec<LoopCtx>,
    /// Enclosing function return type (for `return` inside value-`loop` bodies).
    fn_ret: Ty,
    /// Enclosing function return dimension (`@unit` on the return type).
    fn_ret_dim: Dim,
    /// Enclosing function parameter names (for return-dangling checks).
    fn_params: std::collections::HashSet<String>,
    /// Expected type for constructor inference (`None`, qualified Result
    /// ctors): set by annotated positions (let/call-arg/return) around the
    /// value check, read by the `Variant` arm. Cleared immediately after.
    expected: Option<Ty>,
    /// Call-arg temporaries may be borrowed when the call result cannot
    /// be a reference (ownership temp loans bound the lifetime).
    borrow_temp_ok: bool,
    structs: HashMap<String, StructDef>,
    enums: HashMap<String, EnumDef>,
    hooked: std::collections::HashSet<String>,
    globals: HashMap<String, GlobalInfo>,
    generic_insts: HashMap<String, (String, Vec<Ty>)>,
    /// Module whose items are being registered/checked ("" for the entry).
    cur_module: String,
    /// Entry mode (imp/exp): gates effectful builtins (`sys_run`).
    mode: Mode,
    /// Display path of `cur_module` ("" when unknown - diagnostics unstamped).
    cur_file: String,
    /// Owning module -> display path (empty in single-source mode).
    mod_files: HashMap<String, String>,
    /// (importing module, local name) -> (target module, target name).
    /// Bound once (visibility enforced at bind time, so every alias is
    /// usable). Exported to codegen via `Checked::aliases`.
    aliases: HashMap<(String, String), (String, String)>,
    /// Non-fatal warnings (e.g. deprecated `print`); exported via Checked.
    warns: Vec<Diagnostic>,
    /// Composite instantiations actually printed (`println(v)`); codegen
    /// emits `vfmt_`/`vprint_` helpers exactly for these (gated, like kernels).
    print_insts: std::collections::HashSet<String>,
    is_in_insts: std::collections::HashSet<String>,
    /// Stage-1 functional kernels (see `Checked::fun_kernels`).
    fun_kernels: Vec<(String, Vec<Ty>)>,
    foreign_sigs: HashMap<NodeId, (Vec<Ty>, Ty)>,
    /// Phase 8.2 `foreign "C"` declarations.
    foreign_decls: Vec<ForeignDecl>,
    /// NodeId -> resolved dimension (units of measure; absent =
    /// dimensionless). Exported via `Checked::dims` for scale conversions.
    dims: HashMap<NodeId, Dim>,
    /// FunDecl id -> parameter dimensions (exported via `Checked`).
    param_dims: HashMap<NodeId, Vec<Dim>>,
    /// Declared allocation regions (`name -> byte capacity`).
    regions: HashMap<String, usize>,
    /// FunDecl id -> whether function has `noalloc` effect contract.
    fun_noalloc: HashMap<NodeId, bool>,
    /// Active `noalloc` contract `(fn_name, span)` while checking a function body.
    cur_noalloc: Option<(String, Span)>,
    /// Effect accumulation for the function currently being checked.
    cur_effects: Effects,
    cur_fn_id: Option<crate::ast::NodeId>,
    fn_direct: HashMap<crate::ast::NodeId, Effects>,
    fn_edges: HashMap<crate::ast::NodeId, Vec<crate::ast::NodeId>>,
    /// Wasm-gated builtin call sites per function (name, span);
    /// reported only when reachable from the entry point (S4).
    gated_sites: HashMap<crate::ast::NodeId, Vec<(Span, String)>>, 
}

/// Operands for `check_binary` (bundled: clippy arity limit).
struct BinCheck<'a> {
    id: NodeId,
    span: Span,
    op: BinOp,
    lt: &'a Ty,
    rt: &'a Ty,
    ld: &'a Dim,
    rd: &'a Dim,
    lhs: Option<&'a Expr>,
    rhs: Option<&'a Expr>,
}

/// Resolved call operands (bundled: clippy arity limit, like BinCheck).
struct CallArgs<'a> {
    id: NodeId,
    span: Span,
    name: &'a str,
    args: &'a [Expr],
    pt: Vec<Ty>,
    rt: Ty,
    pdims: Vec<Dim>,
    ret_dim: Dim,
}

/// Whether a statement tree contains a `return` at any depth. Cremona has no
/// closures, so every `return` is function-level; value-position blocks
/// (`check_block_expr`) reject them with E0800 instead of checking against
/// a dummy `()` return type (which produced a bogus "`return` value is T,
/// but function returns ()").
/// Builtin nominal type names share C type names with user ADTs; user
/// redefinitions are rejected (E0401) in `register_adts` instead of
/// shadowing (shadowing produced conflicting C declarations).
fn is_builtin_type_name(name: &str) -> bool {
    matches!(
        name,
        "Int32"
            | "Int64"
            | "Float64"
            | "Bool"
            | "String"
            | "Unit"
            | "Vec"
            | "Option"
            | "Result"
            | "Missing"
            | "Rng"
            | "Mat"
            | "Factor"
            | "StringIndex"
            | "Bytes"
            | "Map"
            | "ArrayD"
            | "Array"
            | "Array1"
            | "Array2"
            | "Array3"
            | "Array4"
            | "Array5"
            | "Array6"
            | "Array7"
            | "Array8"
    )
}

fn stmt_tree_has_return(s: &Stmt) -> bool {
    match s {
        Stmt::Return { .. } => true,
        Stmt::Var { init, .. } => expr_tree_has_return(init),
        Stmt::Expr { expr, .. } => expr_tree_has_return(expr),
        Stmt::If {
            cond,
            then_b,
            else_b,
            ..
        } => {
            expr_tree_has_return(cond)
                || block_tree_has_return(then_b)
                || else_b.as_ref().is_some_and(|b| block_tree_has_return(b))
        }
        Stmt::Match {
            scrutinee, arms, ..
        } => {
            expr_tree_has_return(scrutinee)
                || arms.iter().any(|a| {
                    a.guard.as_ref().is_some_and(expr_tree_has_return)
                        || block_tree_has_return(&a.body)
                })
        }
        Stmt::While { cond, body, .. } => expr_tree_has_return(cond) || block_tree_has_return(body),
        Stmt::For { iter, body, .. } => {
            let it = match iter {
                ForIter::Range { lo, hi, .. } => {
                    expr_tree_has_return(lo) || expr_tree_has_return(hi)
                }
                ForIter::Each { vec } => expr_tree_has_return(vec),
            };
            it || block_tree_has_return(body)
        }
        Stmt::Loop { body, .. } => block_tree_has_return(body),
        Stmt::LetElse {
            scrutinee, else_b, ..
        } => expr_tree_has_return(scrutinee) || block_tree_has_return(else_b),
        Stmt::Break { value, .. } => value.as_ref().is_some_and(expr_tree_has_return),
        Stmt::Continue { .. } => false,
    }
}

fn block_tree_has_return(b: &Block) -> bool {
    b.stmts.iter().any(stmt_tree_has_return)
        || b.tail.as_ref().is_some_and(|t| expr_tree_has_return(t))
}

fn expr_tree_has_return(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Bool(_)
        | ExprKind::Str(_)
        | ExprKind::Var(_) => false,
        ExprKind::Call { args, .. } | ExprKind::Variant { args, .. } => {
            args.iter().any(expr_tree_has_return)
        }
        ExprKind::AssocCall(call) => call.args.iter().any(expr_tree_has_return),
        ExprKind::Binary { lhs, rhs, .. } => expr_tree_has_return(lhs) || expr_tree_has_return(rhs),
        ExprKind::Unary { expr, .. }
        | ExprKind::Cast { expr, .. }
        | ExprKind::AsUnit { expr, .. }
        | ExprKind::AddrOf { expr, .. }
        | ExprKind::RawAddrOf { expr }
        | ExprKind::Field { base: expr, .. }
        | ExprKind::OptField { base: expr, .. }
        | ExprKind::Try { expr } => expr_tree_has_return(expr),
        ExprKind::Index { base, indices } => {
            expr_tree_has_return(base) || indices.iter().any(expr_tree_has_return)
        }
        ExprKind::Assign { value, .. } => expr_tree_has_return(value),
        ExprKind::If {
            cond,
            then_b,
            else_b,
            ..
        } => {
            expr_tree_has_return(cond)
                || block_tree_has_return(then_b)
                || else_b.as_ref().is_some_and(|b| block_tree_has_return(b))
        }
        ExprKind::Match {
            scrutinee, arms, ..
        } => {
            expr_tree_has_return(scrutinee)
                || arms.iter().any(|a| {
                    a.guard.as_ref().is_some_and(expr_tree_has_return)
                        || block_tree_has_return(&a.body)
                })
        }
        ExprKind::Loop { body, .. } => block_tree_has_return(body),
        ExprKind::Block(b) | ExprKind::UnsafeBlock { body: b, .. } => block_tree_has_return(b),
        ExprKind::InlineAsm(_) | ExprKind::InlineForeign(_) => false,
        ExprKind::StructLit { fields, .. } => {
            fields.iter().any(|(_, _, f)| expr_tree_has_return(f))
        }
        ExprKind::VecMacro { elems, .. } => elems.iter().any(expr_tree_has_return),
        ExprKind::VecRepeat { value, .. } => expr_tree_has_return(value),
        ExprKind::Method { receiver, args, .. } => {
            expr_tree_has_return(receiver) || args.iter().any(expr_tree_has_return)
        }
    }
}

impl Cx {
    fn tag_effects(&mut self, e: Effects) {
        self.cur_effects.union(e);
    }

    fn record_edge(&mut self, callee: crate::ast::NodeId) {
        if let Some(fid) = self.cur_fn_id {
            self.fn_edges.entry(fid).or_default().push(callee);
        }
    }

    fn err(
        &mut self,
        code: &'static str,
        span: Span,
        msg: impl Into<String>,
        help: Option<String>,
    ) {
        let mut d = Diagnostic::error(code, span, msg);
        if let Some(h) = help {
            d = d.with_help(h);
        }
        // Multi-file mode: attribute to the module under registration/check
        // so errors render against the right file (stays None single-source).
        if !self.cur_file.is_empty() {
            d = d.with_file(self.cur_file.clone());
        }
        // dedupe
        if let Some(l) = self.errs.last() {
            if l.code == code && l.message == d.message && l.span == d.span {
                return;
            }
        }
        self.errs.push(d);
    }

    /// Push a non-fatal warning (file-stamped like errors, but compilation
    /// continues and succeeds).
    fn warn(&mut self, code: &'static str, span: Span, msg: impl Into<String>) {
        let mut d = Diagnostic::warning(code, span, msg);
        if !self.cur_file.is_empty() {
            d = d.with_file(self.cur_file.clone());
        }
        self.warns.push(d);
    }

    fn info(&mut self, code: &'static str, span: Span, msg: impl Into<String>) {
        let mut d = Diagnostic::info(code, span, msg);
        if !self.cur_file.is_empty() {
            d = d.with_file(self.cur_file.clone());
        }
        self.warns.push(d);
    }

    /// Whether a place contains an index layer (nested index stores are
    /// rejected: only the outermost index carries a bounds check).
    fn place_has_index(p: &Place) -> bool {
        match p {
            Place::Index { .. } => true,
            Place::Field { base, .. } => Self::place_has_index(base),
            Place::Deref { inner, .. } => Self::place_has_index(inner),
            Place::Var(_, _) => false,
        }
    }

    fn place_root_var(p: &Place) -> Option<&str> {
        match p {
            Place::Var(name, _) => Some(name.as_str()),
            Place::Field { base, .. } | Place::Index { base, .. } => Self::place_root_var(base),
            Place::Deref { .. } => None,
        }
    }

    /// Type-check one indexing operation and return the element type.
    /// Shared by expression reads and assignment places so `v[i]`, `m[i, j]`,
    /// arity diagnostics, and index-type diagnostics cannot diverge.
    fn check_index_operands(&mut self, span: Span, bt: &Ty, indices: &[Expr]) -> Option<Ty> {
        // An index is never typed by the surrounding expression; clear
        // `expected` so `w[0]` in a Float64 assignment still infers the
        // literal index as an integer.
        let saved_exp = self.expected.take();
        let mut idx_tys = Vec::with_capacity(indices.len());
        let mut idx_err = false;
        for idx in indices {
            let it = self.check_expr(idx);
            if ty_has_error(&it) {
                idx_err = true;
            }
            idx_tys.push(it);
        }
        self.expected = saved_exp;
        if ty_has_error(bt) {
            return None;
        }
        if matches!(
            bt,
            Ty::Generic { base, args } if base == "StringIndex" && args.is_empty()
        ) {
            self.err(
                "E0401",
                span,
                "StringIndex cannot be indexed (use `.get(key)` or `.get_or_insert(key)`)",
                None,
            );
            return None;
        }
        for (idx, it) in indices.iter().zip(idx_tys.iter()) {
            if !matches!(it, Ty::Int32 | Ty::Int64) && !ty_has_error(it) {
                self.err(
                    "E0201",
                    idx.span,
                    format!("index must be Int32/Int64, found {}", it.name()),
                    None,
                );
                idx_err = true;
            }
        }
        if idx_err {
            return None;
        }
        let bt = match bt {
            Ty::Reference { inner, .. } => inner.as_ref(),
            other => other,
        };
        match bt {
            Ty::Generic { base, args } if base == "Vec" && args.len() == 1 => {
                if indices.len() != 1 {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "Vec indexing takes exactly 1 index, found {}",
                            indices.len()
                        ),
                        None,
                    );
                    return None;
                }
                Some(args[0].clone())
            }
            Ty::Generic { base, args }
                if (bounded_vec_cap(base).is_some()
                    || bounded_region_vec_info(base).is_some()
                    || arena_vec_region(base).is_some())
                    && args.len() == 1 =>
            {
                if indices.len() != 1 {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "collection indexing takes exactly 1 index, found {}",
                            indices.len()
                        ),
                        None,
                    );
                    return None;
                }
                Some(args[0].clone())
            }
            Ty::Generic { base, args } if base == "Mat" && args.is_empty() => {
                if indices.len() != 2 {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "Mat indexing takes exactly 2 indices, found {}",
                            indices.len()
                        ),
                        None,
                    );
                    return None;
                }
                Some(Ty::Float64)
            }
            Ty::Generic { base, args } if base == "ArrayD" && args.len() == 1 => {
                if indices.is_empty() || indices.len() > 32 {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "ArrayD indexing takes 1 to 32 indices, found {}",
                            indices.len()
                        ),
                        None,
                    );
                    return None;
                }
                Some(args[0].clone())
            }
            Ty::Generic { base, args } if args.len() == 1 && array_rank(base).is_some() => {
                let rank = array_rank(base).expect("array rank");
                if indices.len() != rank {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "Array<T, N> indexing takes exactly {} indices, found {}",
                            rank,
                            indices.len()
                        ),
                        None,
                    );
                    return None;
                }
                Some(args[0].clone())
            }
            _ => {
                self.err(
                    "E0401",
                    span,
                    format!(
                        "type {} cannot be indexed (use `v[i]` for Vec, `m[i, j]` for Mat, or `a[i, j, ...]` for arrays)",
                        bt.name()
                    ),
                    None,
                );
                None
            }
        }
    }

    /// Resolve an assignment target to (type, mutable?, dimension). `var`
    /// roots need mutable bindings; `*r` needs `&mut`; field paths recurse.
    /// Only `Var` roots and dereferences carry dimensions (fields and
    /// indices are dimensionless: neither can be `@`-annotated).
    fn check_place(&mut self, target: &Place) -> Option<(Ty, bool, Dim)> {
        match target {
            Place::Var(name, span) => match self.lookup(name).cloned() {
                Some(l) => Some((l.ty, l.mutable, l.dim)),
                None => match self.globals.get(name).cloned() {
                    Some(g) => Some((g.ty, g.mutable, Dim::dimensionless())),
                    None => {
                        self.err("E0401", *span, format!("unknown variable `{}`", name), None);
                        None
                    }
                },
            },
            Place::Field { base, field, span } => {
                let (bt, bmut, _) = self.check_place(base)?;
                // Primary `.value` deref for Pointer<T> and Reference<T>/MutableReference<T>.
                if field == "value" {
                    if let Ty::Pointer { inner } = bt {
                        return Some((*inner.clone(), true, Dim::dimensionless()));
                    }
                    if let Ty::Reference { mutable, inner, .. } = &bt {
                        let has_value_field = match inner.as_ref() {
                Ty::Struct(sn) => self
                                .structs
                                .get(sn)
                                .map(|d| d.fields.iter().any(|(f, _)| f == "value"))
                                .unwrap_or(false),
                            _ => false,
                        };
                        if !has_value_field {
                            return Some((inner.as_ref().clone(), *mutable, Dim::dimensionless()));
                        }
                    }
                }
                // Auto-deref: field access through a reference resolves into
                // the referent struct (mirrors the expression-position rule).
                // Mutability then comes from the borrow (`&mut`), not the
                // holder binding (`val m = &mut p` writes through `m.y`).
                let (bt, bmut) = match bt {
                    Ty::Reference { mutable, inner, .. } => (*inner.clone(), mutable),
                    t => (t, bmut),
                };
                match bt {
                Ty::Struct(sn) => match self.structs.get(&sn).cloned() {
                        Some(def) => match def.fields.iter().find(|(f, _)| f == field) {
                            Some((_, fty)) => Some((fty.clone(), bmut, Dim::dimensionless())),
                            None => {
                                self.err(
                                    "E0401",
                                    *span,
                                    format!("unknown field `{}.{}`", sn, field),
                                    None,
                                );
                                None
                            }
                        },
                        None => None,
                    },
                    _ => {
                        if !ty_has_error(&bt) {
                            self.err(
                                "E0201",
                                *span,
                                format!("type {} has no fields", bt.name()),
                                None,
                            );
                        }
                        None
                    }
                }
            }
            Place::Deref { inner, span } => {
                let (bt, _, bdim) = self.check_place(inner)?;
                match bt {
                    Ty::Pointer { inner } => Some((*inner.clone(), true, bdim)),
                    Ty::Reference {
                        mutable: true,
                        inner,
                        ..
                    } => Some((*inner.clone(), true, bdim)),
                    Ty::Reference { mutable: false, .. } => {
                        self.err(
                            "E0201",
                            *span,
                            "cannot assign through a read-only `Reference<T>`; use `MutableReference<T>` (or `&mut`)",
                            None,
                        );
                        None
                    }
                    _ => {
                        if !ty_has_error(&bt) {
                            self.err(
                                "E0201",
                                *span,
                                format!("cannot dereference {}", bt.name()),
                                None,
                            );
                        }
                        None
                    }
                }
            }
            Place::Index {
                base,
                indices,
                span,
            } => {
                if Self::place_has_index(base) {
                    self.err(
                        "E0201",
                        *span,
                        "nested index assignment is not supported (bind the inner element first)",
                        None,
                    );
                    return None;
                }
                let (bt, bmut, _) = self.check_place(base)?;
                if ty_has_error(&bt) {
                    return None;
                }
                let (inner_bt, eff_mut) = match &bt {
                    Ty::Reference { inner, mutable, .. } => (inner.as_ref(), *mutable),
                    other => (other, bmut),
                };
                let et = self.check_index_operands(*span, inner_bt, indices)?;
                Some((et, eff_mut, Dim::dimensionless()))
            }
        }
    }

    /// Root variable of a borrowable place (`x`, `a.b.c`, `*r`, ...).
    /// Anything else (calls, literals, operators) is a temporary.
    fn borrow_root(e: &Expr) -> Option<String> {
        match &e.kind {
            ExprKind::Var(n) => Some(n.clone()),
            ExprKind::Field { base, .. } => Self::borrow_root(base),
            ExprKind::Unary {
                op: UnOp::Deref,
                expr,
            } => Self::borrow_root(expr),
            _ => None,
        }
    }

    fn lookup(&self, name: &str) -> Option<&Local> {
        for scope in self.locals.iter().rev() {
            if let Some(l) = scope.get(name) {
                return Some(l);
            }
        }
        None
    }

    /// Enter a module's registration/check context (file attribution follows).
    fn set_mod(&mut self, module: &str) {
        self.cur_module = module.to_string();
        self.cur_file = self.mod_files.get(module).cloned().unwrap_or_default();
    }

    /// Resolve a function name from the current module: own items first, then
    /// imports (bound only when `pub`, so every hit is callable). Returns the
    /// FunDecl id for the shared signature table. Arity-keyed (J1): same
    /// names with different arities coexist.
    fn resolve_fun(&self, name: &str, arity: usize) -> Option<NodeId> {
        let own = crate::resolver::qname(&self.cur_module, name);
        if let Some(id) = self.fun_names.get(&(own, arity)) {
            return Some(*id);
        }
        if let Some((tm, tn)) = self
            .aliases
            .get(&(self.cur_module.clone(), name.to_string()))
        {
            let tq = crate::resolver::qname(tm, tn);
            return self.fun_names.get(&(tq, arity)).copied();
        }
        None
    }

    /// All FunDecl ids sharing (name, arity): the single fast-path id when
    /// there is no overload set, every member in declaration order when the
    /// same name + arity carries differing parameter types.
    fn resolve_all(&self, name: &str, arity: usize) -> Vec<NodeId> {
        let own = crate::resolver::qname(&self.cur_module, name);
        if let Some(ids) = self.fun_overloads.get(&(own.clone(), arity)) {
            return ids.clone();
        }
        if let Some((tm, tn)) = self
            .aliases
            .get(&(self.cur_module.clone(), name.to_string()))
        {
            let tq = crate::resolver::qname(tm, tn);
            if let Some(ids) = self.fun_overloads.get(&(tq.clone(), arity)) {
                return ids.clone();
            }
            if let Some(id) = self.fun_names.get(&(tq, arity)) {
                return vec![*id];
            }
            return vec![];
        }
        self.fun_names
            .get(&(own, arity))
            .map(|id| vec![*id])
            .unwrap_or_default()
    }

    /// Any-arity existence (builtin/ctor shadowing checks).
    fn fun_name_exists(&self, name: &str) -> bool {
        let own = crate::resolver::qname(&self.cur_module, name);
        if self.fun_names.keys().any(|(q, _)| q == &own) {
            return true;
        }
        if let Some((tm, tn)) = self
            .aliases
            .get(&(self.cur_module.clone(), name.to_string()))
        {
            let tq = crate::resolver::qname(tm, tn);
            return self.fun_names.keys().any(|(q, _)| q == &tq);
        }
        false
    }

    /// Known arities for diagnostics ("takes 1 or 3 arguments").
    fn fun_arities(&self, name: &str) -> Vec<usize> {
        let mut out = vec![];
        let own = crate::resolver::qname(&self.cur_module, name);
        for (q, a) in self.fun_names.keys() {
            if q == &own && !out.contains(a) {
                out.push(*a);
            }
        }
        if let Some((tm, tn)) = self
            .aliases
            .get(&(self.cur_module.clone(), name.to_string()))
        {
            let tq = crate::resolver::qname(tm, tn);
            for (q, a) in self.fun_names.keys() {
                if q == &tq && !out.contains(a) {
                    out.push(*a);
                }
            }
        }
        out.sort_unstable();
        out
    }

    /// Resolve a type name like `resolve_fun` (structs + enums share one
    /// namespace). Returns the qualified name for the global tables.
    fn resolve_type(&self, name: &str) -> Option<String> {
        let own = crate::resolver::qname(&self.cur_module, name);
        if self.structs.contains_key(&own) || self.enums.contains_key(&own) {
            return Some(own);
        }
        if let Some((tm, tn)) = self
            .aliases
            .get(&(self.cur_module.clone(), name.to_string()))
        {
            let tq = crate::resolver::qname(tm, tn);
            if self.structs.contains_key(&tq) || self.enums.contains_key(&tq) {
                return Some(tq);
            }
        }
        None
    }

    /// Bind every import to its target qualified name (Phase H, runs once
    /// after registration, before bodies). Checks: target module loaded,
    /// name exists there, `pub` visibility, no alias clashes. All E0401
    /// except a missing module (E0701 - resolver guarantees files, but an
    /// empty module declares no items to anchor on).
    fn bind_imports(&mut self, prog: &Program) {
        // (module, name) -> (qualified, is_pub) over all declarations.
        let mut decls: HashMap<(String, String), (String, bool)> = HashMap::new();
        for f in &prog.funs {
            // Non-entry `main`s were skipped at registration; never importable.
            if f.name == "main" && !f.module.is_empty() {
                continue;
            }
            decls.insert(
                (f.module.clone(), f.name.clone()),
                (crate::resolver::qname(&f.module, &f.name), f.is_pub),
            );
        }
        for d in &prog.structs {
            decls.insert(
                (d.module.clone(), d.name.clone()),
                (crate::resolver::qname(&d.module, &d.name), d.is_pub),
            );
        }
        for d in &prog.enums {
            decls.insert(
                (d.module.clone(), d.name.clone()),
                (crate::resolver::qname(&d.module, &d.name), d.is_pub),
            );
        }
        let modules: std::collections::HashSet<&str> =
            decls.keys().map(|(m, _)| m.as_str()).collect();
        for imp in &prog.imports {
            self.set_mod(&imp.from);
            let target_mod = imp.path.join(".");
            for item in &imp.items {
                let local = item.local().to_string();
                // Alias clash: own item or an earlier alias in this module.
                let own_hit = decls.contains_key(&(imp.from.clone(), local.clone()));
                let alias_hit = self
                    .aliases
                    .contains_key(&(imp.from.clone(), local.clone()));
                if own_hit || alias_hit {
                    self.err(
                        "E0401",
                        item.span,
                        format!("imported name `{}` clashes with a local definition", local),
                        Some("rename the import with `as`".into()),
                    );
                    continue;
                }
                match decls.get(&(target_mod.clone(), item.name.clone())) {
                    None => {
                        // Distinguish "no such module" from "no such item".
                        if !modules.contains(target_mod.as_str()) && target_mod != imp.from {
                            self.err(
                                "E0701",
                                item.span,
                                format!(
                                    "unresolved module `{}` (no such module loaded)",
                                    target_mod
                                ),
                                None,
                            );
                        } else {
                            self.err(
                                "E0401",
                                item.span,
                                format!("unknown name `{}` in module `{}`", item.name, target_mod),
                                None,
                            );
                        }
                    }
                    Some((_, is_pub)) => {
                        if !is_pub {
                            self.err(
                                "E0401",
                                item.span,
                                format!(
                                    "`{}` is private in module `{}` (declare it `pub`)",
                                    item.name, target_mod
                                ),
                                None,
                            );
                            continue;
                        }
                        self.aliases.insert(
                            (imp.from.clone(), local),
                            (target_mod.clone(), item.name.clone()),
                        );
                    }
                }
            }
        }
        self.set_mod("");
    }

    /// Phase 1b: register struct/enum names so fields can reference them.
    fn register_adts(&mut self, prog: &Program) {
        for d in &prog.structs {
            self.set_mod(&d.module);
            let q = crate::resolver::qname(&d.module, &d.name);
            if is_builtin_type_name(&d.name) {
                // Shadowing a builtin type breaks codegen (shared C type
                // names), so it is rejected rather than shadowed.
                self.err(
                    "E0401",
                    d.name_span,
                    format!(
                        "`{}` is a builtin type name and cannot be redefined",
                        d.name
                    ),
                    Some("rename the type".into()),
                );
                continue;
            }
            if self.structs.contains_key(&q)
                || self.enums.contains_key(&q)
                || self.fun_names.keys().any(|(n, _)| n == &q)
            {
                self.err(
                    "E0401",
                    d.name_span,
                    format!("duplicate definition of `{}`", d.name),
                    None,
                );
                continue;
            }
            let def = match &d.kind {
                StructKind::Named(fs) => StructDef {
                    fields: fs.iter().map(|f| (f.name.clone(), f.ty.clone())).collect(),
                    is_tuple: false,
                },
                StructKind::Tuple(ts) => StructDef {
                    fields: ts
                        .iter()
                        .enumerate()
                        .map(|(i, t)| (format!("_{}", i), t.clone()))
                        .collect(),
                    is_tuple: true,
                },
                StructKind::Unit => StructDef {
                    fields: vec![],
                    is_tuple: false,
                },
            };
            self.structs.insert(q, def);
        }
        for d in &prog.enums {
            self.set_mod(&d.module);
            let q = crate::resolver::qname(&d.module, &d.name);
            if is_builtin_type_name(&d.name) {
                self.err(
                    "E0401",
                    d.name_span,
                    format!(
                        "`{}` is a builtin type name and cannot be redefined",
                        d.name
                    ),
                    Some("rename the type".into()),
                );
                continue;
            }
            if self.enums.contains_key(&q)
                || self.structs.contains_key(&q)
                || self.fun_names.keys().any(|(n, _)| n == &q)
            {
                self.err(
                    "E0401",
                    d.name_span,
                    format!("duplicate definition of `{}`", d.name),
                    None,
                );
                continue;
            }
            let mut seen = std::collections::HashSet::new();
            let mut variants = vec![];
            for v in &d.variants {
                if !seen.insert(v.name.clone()) {
                    self.err(
                        "E0401",
                        v.span,
                        format!("duplicate variant `{}`", v.name),
                        None,
                    );
                    continue;
                }
                variants.push((v.name.clone(), v.payload.clone()));
            }
            self.enums.insert(q, EnumDef { variants });
        }
        self.set_mod("");
    }

    /// Mangled key for a builtin generic instantiation.
    fn inst_key(base: &str, args: &[Ty]) -> String {
        let inner: Vec<String> = args.iter().map(Self::ty_key).collect();
        format!("{}<{}>", base, inner.join(","))
    }

    /// Record a `Vec<T>` instantiation for codegen.
    fn record_vec_inst(&mut self, t: &Ty) {
        // Full recording (outer + nested inners + `Option<T>` pop/get support):
        // `Vec<Option<Int32>>` needs the inner `Option<Int32>` layout too.
        self.record_ty(&Ty::Generic {
            base: "Vec".to_string(),
            args: vec![t.clone()],
        });
    }

    /// Record a result type and any nested instantiations (`Result<Vec<T>, E>`
    /// needs all three layouts). Idempotent. A `Vec<T>` additionally implies
    /// `Option<T>` (pop/get signatures reference it).
    fn record_ty(&mut self, ty: &Ty) {
        if let Ty::Generic { base, args } = ty {
            if base == "Vec"
                || base == "Option"
                || base == "Result"
                || base == "Missing"
                || base == "Rng"
                || base == "Mat"
                || base == "Factor"
                || base == "StringIndex"
                || base == "Map"
                || base == "ArrayD"
                || base == "Arena"
                || base == "Idx"
                || base == "Pair"
                || array_rank(base).is_some()
                || bounded_vec_cap(base).is_some()
                || bounded_str_cap(base).is_some()
                || bounded_region_vec_info(base).is_some()
                || arena_vec_region(base).is_some()
            {
                for a in args {
                    self.record_ty(a);
                }
                let key = Self::inst_key(base, args);
                let is_new = self
                    .generic_insts
                    .insert(key, (base.clone(), args.clone()))
                    .is_none();
                if !is_new {
                    return;
                }
                if (bounded_vec_cap(base).is_some() || bounded_region_vec_info(base).is_some())
                    && args.len() == 1
                {
                    self.record_ty(&Ty::Generic {
                        base: "Option".to_string(),
                        args: vec![args[0].clone()],
                    });
                    self.record_ty(&Ty::Generic {
                        base: "Result".to_string(),
                        args: vec![Ty::Unit, Ty::Str],
                    });
                }
                if arena_vec_region(base).is_some() && args.len() == 1 {
                    self.record_ty(&Ty::Generic {
                        base: "Option".to_string(),
                        args: vec![args[0].clone()],
                    });
                }
                if bounded_str_cap(base).is_some() && args.is_empty() {
                    self.record_ty(&Ty::Generic {
                        base: "Result".to_string(),
                        args: vec![Ty::Unit, Ty::Str],
                    });
                    self.record_ty(&Ty::Generic {
                        base: "Result".to_string(),
                        args: vec![
                            Ty::Generic { base: base.clone(), args: vec![] },
                Ty::Str,
                        ],
                    });
                }
                // `StringIndex` helpers use `Vec<String>` for `keys` and
                // `Option<Int64>` for `get`, so both layouts must exist even
                // when only the index type appears in the program.
                if base == "StringIndex" && args.is_empty() {
                    self.record_vec_inst(&Ty::Str);
                    self.record_ty(&Ty::Generic {
                        base: "Option".to_string(),
                        args: vec![Ty::Int64],
                    });
                }
                if base == "Map" && args.len() == 2 {
                    let k = args[0].clone();
                    let v = args[1].clone();
                    self.record_ty(&Ty::Generic { base: "Option".to_string(), args: vec![v.clone()] });
                    self.record_ty(&Ty::Generic { base: "Vec".to_string(), args: vec![k] });
                    self.record_ty(&Ty::Generic { base: "Vec".to_string(), args: vec![v] });
                }
                // The Mat kernel block references the `Vec<Float64>` layout
                // for `outer`, `diag`, `col`, and several Result-gated
                // kernels. Record it with every Mat instantiation so a
                // Mat-only program still has complete C types.
                if base == "Mat" && args.is_empty() {
                    self.record_ty(&Ty::Generic {
                        base: "Vec".to_string(),
                        args: vec![Ty::Float64],
                    });
                }
                // `ArrayD<T>` metadata queries return `Vec<Int64>`, and all
                // constructors take that shape type. Record it for every
                // ArrayD instantiation so a signature-only use still emits a
                // complete layout.
                if base == "ArrayD" && args.len() == 1 {
                    self.record_vec_inst(&Ty::Int64);
                }
                // Compile-time-rank arrays reuse the `ArrayD` layout and
                // helpers; record the runtime type so its layout and kernels
                // are emitted before the rank-specific wrappers.
                if array_rank(base).is_some() && args.len() == 1 {
                    self.record_ty(&Ty::Generic {
                        base: "ArrayD".to_string(),
                        args: args.clone(),
                    });
                }
                // Arena get() is always emitted, so Option<T> must exist.
                if base == "Arena" && args.len() == 1 {
                    self.record_ty(&Ty::Generic {
                        base: "Option".to_string(),
                        args: args.clone(),
                    });
                }
                if base == "Vec" && args.len() == 1 {
                    let opt = Ty::Generic {
                        base: "Option".to_string(),
                        args: args.clone(),
                    };
                    let key = Self::inst_key("Option", args);
                    self.generic_insts
                        .insert(key, ("Option".to_string(), args.clone()));
                    let _ = opt;
                }
            }
        }
    }

    /// Key fragment for one (resolved) type argument.
    fn ty_key(ty: &Ty) -> String {
        match ty {
            Ty::Int32 => "i32".to_string(),
            Ty::Int64 => "i64".to_string(),
            Ty::Float64 => "f64".to_string(),
            Ty::Bool => "bool".to_string(),
            Ty::Str => "str".to_string(),
            Ty::Unit => "unit".to_string(),
            Ty::Named(n) => format!("unresolved:{}", n),
            Ty::Struct(n) | Ty::Enum(n) => n.clone(),
            // No nested references in 0.1.0; total fallback.
            Ty::Reference { .. } => "ref".to_string(),
            Ty::Pointer { .. } => "ptr".to_string(),
            Ty::Fn { params, ret } => format!(
                "fn({})->{}",
                params.iter().map(Self::ty_key).collect::<Vec<_>>().join(","),
                Self::ty_key(ret)
            ),
            Ty::Generic { base, args } => Self::inst_key(base, args),
            // Unreachable on success paths (errors abort before lowering).
            Ty::Error => "error".to_string(),
        }
    }

    /// Collect top-level borrow lifetimes in a type (explicit names or
    /// `None` placeholders for elided positions).
    /// Resolve a (possibly nominal/generic) type against primitives +
    /// registered ADTs. Records builtin instantiations for codegen.
    fn resolve_ty(&mut self, ty: &Ty, span: Span) -> Ty {
        match ty {
            Ty::Fn { params, ret } => {
                let rparams: Vec<Ty> =
                    params.iter().map(|t| self.resolve_ty(t, span)).collect();
                let rret = self.resolve_ty(ret, span);
                if rparams.iter().chain(std::iter::once(&rret)).any(has_ref) {
                    self.err(
                        "E0201",
                        span,
                        "references inside function types are not supported",
                        None,
                    );
                    return Ty::Error;
                }
                Ty::Fn {
                    params: rparams,
                    ret: Box::new(rret),
                }
            }
            Ty::Reference {
                lifetime,
                mutable,
                inner,
            } => {
                let r = self.resolve_ty(inner, span);
                if has_ref(&r) {
                    self.err(
                        "E0201",
                        span,
                        "nested references are deferred in 0.1.0 (references only at top level)",
                        None,
                    );
                    return Ty::Error;
                }
                Ty::Reference {
                    lifetime: lifetime.clone(),
                    mutable: *mutable,
                    inner: Box::new(r),
                }
            }
            Ty::Pointer { inner } => {
                let r = self.resolve_ty(inner, span);
                if has_ref(&r) {
                    self.err(
                        "E0201",
                        span,
                        "references inside `Pointer<T>` are not supported",
                        None,
                    );
                    return Ty::Error;
                }
                Ty::Pointer {
                    inner: Box::new(r),
                }
            }
            Ty::Generic { base, args } => {
                let mut resolved = Vec::with_capacity(args.len());
                for a in args {
                    resolved.push(self.resolve_ty(a, span));
                }
                if resolved.iter().any(has_ref) {
                    self.err(
                        "E0201",
                        span,
                        "references inside generic arguments are deferred in 0.1.0",
                        None,
                    );
                    return Ty::Error;
                }
                match (base.as_str(), resolved.len()) {
                    ("Option", 1)
                    | ("Result", 2)
                    | ("Vec", 1)
                    | ("Missing", 1)
                    | ("Rng", 0)
                    | ("Mat", 0)
                    | ("Factor", 0)
                    | ("StringIndex", 0)
                    | ("Bytes", 0)
                    | ("BytesView", 0)
                    | ("FileHandle", 0)
                    | ("MappedFile", 0)
                    | ("ArrayD", 1)
                    | ("Arena", 1)
                    | ("Idx", 1)
                    | ("Pair", 1)
                    | ("F64x4", 0)
                    | ("I32x8", 0) => {
                        let t = Ty::Generic {
                            base: base.clone(),
                            args: resolved,
                        };
                        self.record_ty(&t);
                        t
                    }
                    ("Map", 2) => {
                        // Phase 3 (this release): keys String or Int64.
                        let k = &resolved[0];
                        if !matches!(k, Ty::Str | Ty::Int64) {
                            self.err(
                                "E0201",
                                span,
                                format!("`Map` keys must be String or Int64, found {}", k.name()),
                                Some("use an `Idx<T>`/`Arena<T>` handle for structural keys".into()),
                            );
                            return Ty::Error;
                        }
                        // Map<String/Int64, V> for any non-ref value type.
                        if matches!(k, Ty::Str | Ty::Int64) && !has_ref(&resolved[1]) && !ty_has_error(&resolved[1]) {
                            let t = Ty::Generic { base: "Map".to_string(), args: resolved.clone() };
                            self.record_ty(&t);
                            t
                        } else {
                            self.err(
                                "E0201",
                                span,
                                format!("`Map<{},{}>` is not supported (keys: String/Int64; values: Int32/Int64/Float64/Bool/String)", k.name(), resolved[1].name()),
                                Some("use `Arena<T>`+`Idx<T>` for structural keys".into()),
                            );
                            Ty::Error
                        }
                    }
                    ("Read", _) | ("Write", _) => {
                        self.err(
                            "E0201",
                            span,
                            format!(
                                "`{}<T>` is a binding permission qualifier and cannot be nested or used as a value/return type",
                                base
                            ),
                            Some("use `Read<T>` or `Write<T>` only on `var` bindings, `global var`, or function parameters".into()),
                        );
                        Ty::Error
                    }
                    _ if (array_rank(base).is_some()
                        || bounded_vec_cap(base).is_some()
                        || bounded_region_vec_info(base).is_some()
                        || arena_vec_region(base).is_some())
                        && resolved.len() == 1 =>
                    {
                        if let Some((_, region)) = bounded_region_vec_info(base) {
                            if !self.regions.contains_key(region) {
                                self.err(
                                    "E0201",
                                    span,
                                    format!("unknown allocation region `{}`", region),
                                    Some(format!("declare `region {};` at top level or use `Arena`/`Stack`/`Heap`", region)),
                                );
                                return Ty::Error;
                            }
                        }
                        if let Some(region) = arena_vec_region(base) {
                            if !self.regions.contains_key(region) {
                                self.err(
                                    "E0201",
                                    span,
                                    format!("unknown allocation region `{}`", region),
                                    Some(format!("declare `region {};` at top level or use `Arena`/`Stack`/`Heap`", region)),
                                );
                                return Ty::Error;
                            }
                        }
                        let t = Ty::Generic {
                            base: base.clone(),
                            args: resolved,
                        };
                        self.record_ty(&t);
                        t
                    }
                    _ if bounded_str_cap(base).is_some() && resolved.is_empty() => {
                        let t = Ty::Generic {
                            base: base.clone(),
                            args: vec![],
                        };
                        self.record_ty(&t);
                        t
                    }
                    _ => {
                        self.err(
                            "E0201",
                            span,
                            format!("unknown generic type `{}`, or wrong arity", base),
                            Some("only `Option<T>`, `Result<T, E>`, `Vec<T>`, `Missing<T>`, `Rng`, `Mat`, `Factor`, `StringIndex`, `ArrayD<T>` and `Array<T, N>` are supported".into()),
                        );
                        Ty::Error
                    }
                }
            }
            Ty::Named(n) => match n.as_str() {
                // Bare `Mat`/`Rng` annotations (parser only makes Generics
                // with `<...>`; these arity-0 builtins never take args).
                "Mat" | "Rng" | "Factor" | "StringIndex" | "Bytes" | "BytesView" | "FileHandle" | "MappedFile" | "F64x4" | "I32x8" => {
                    if n == "StringIndex" {
                        self.warn(
                            "W1008",
                            span,
                            "`StringIndex` is deprecated; use `Map<String,Int64>`",
                        );
                    }
                    let t = Ty::Generic {
                        base: n.clone(),
                        args: vec![],
                    };
                    self.record_ty(&t);
                    t
                }
                _ => match self.resolve_type(n) {
                    Some(q) if self.structs.contains_key(&q) => Ty::Struct(q),
                    Some(q) => Ty::Enum(q),
                    None => {
                        self.err(
                            "E0201",
                            span,
                            format!("unknown type `{}`", n),
                            Some("expected Int32, Int64, Float64, Bool, String, StringIndex, or a declared struct/enum".into()),
                        );
                        Ty::Error
                    }
                },
            },
            other => other.clone(),
        }
    }

    /// Phase 2: resolve ADT field/payload types in place; reject type cycles
    /// (no Box/pointer indirection exists in 0.1.0, so any cycle is unsized).
    fn resolve_adts(&mut self, prog: &mut Program) {
        for d in &prog.structs {
            // Field types may reference imported types: resolve in the
            // declaring module's context.
            self.set_mod(&d.module.clone());
            // Field spans for diagnostics (tuple fields reuse the name span).
            let fspans: Vec<Span> = match &d.kind {
                StructKind::Named(fs) => fs.iter().map(|f| f.span).collect(),
                StructKind::Tuple(ts) => vec![d.name_span; ts.len()],
                StructKind::Unit => vec![],
            };
            let q = crate::resolver::qname(&d.module, &d.name);
            let current: Vec<Ty> = match self.structs.get(&q) {
                Some(x) => x.fields.iter().map(|(_, t)| t.clone()).collect(),
                None => continue, // duplicate; already reported
            };
            let mut resolved = Vec::with_capacity(current.len());
            for (i, r) in current.iter().enumerate() {
                let sp = fspans.get(i).copied().unwrap_or(d.name_span);
                resolved.push(self.resolve_ty(r, sp));
            }
            if resolved.iter().any(has_ref) {
                self.err(
                    "E0201",
                    d.name_span,
                    format!(
                        "references in struct `{}` fields are deferred in 0.1.0",
                        d.name
                    ),
                    None,
                );
            }
            let q = crate::resolver::qname(&d.module, &d.name);
            if let Some(def) = self.structs.get_mut(&q) {
                for ((_, fty), r) in def.fields.iter_mut().zip(resolved) {
                    *fty = r;
                }
            }
        }
        for d in &prog.enums {
            self.set_mod(&d.module.clone());
            // Payload spans are not tracked; use the variant span.
            let vspans: Vec<Span> = d.variants.iter().map(|v| v.span).collect();
            let q = crate::resolver::qname(&d.module, &d.name);
            let current: Vec<Vec<Ty>> = match self.enums.get(&q) {
                Some(x) => x.variants.iter().map(|(_, ts)| ts.clone()).collect(),
                None => continue, // duplicate; already reported
            };
            let mut resolved_all = Vec::with_capacity(current.len());
            for (i, pts) in current.iter().enumerate() {
                let sp = vspans.get(i).copied().unwrap_or(d.name_span);
                let mut out = Vec::with_capacity(pts.len());
                for pt in pts {
                    out.push(self.resolve_ty(pt, sp));
                }
                resolved_all.push(out);
            }
            if resolved_all.iter().any(|r| r.iter().any(has_ref)) {
                self.err(
                    "E0201",
                    d.name_span,
                    format!(
                        "references in enum `{}` payloads are deferred in 0.1.0",
                        d.name
                    ),
                    None,
                );
            }
            let q = crate::resolver::qname(&d.module, &d.name);
            if let Some(def) = self.enums.get_mut(&q) {
                for ((_, pts), r) in def.variants.iter_mut().zip(resolved_all) {
                    *pts = r;
                }
            }
        }
        // Cycle check over the nominal dependency graph.
        let mut color: HashMap<String, u8> = HashMap::new();
        let structs = self.structs.clone();
        let enums = self.enums.clone();
        let mut spans: HashMap<String, Span> = HashMap::new();
        for d in &prog.structs {
            spans.insert(crate::resolver::qname(&d.module, &d.name), d.name_span);
        }
        for d in &prog.enums {
            spans.insert(crate::resolver::qname(&d.module, &d.name), d.name_span);
        }
        for name in structs
            .keys()
            .chain(enums.keys().filter(|n| !structs.contains_key(*n)))
        {
            if color.get(name).copied().unwrap_or(0) == 0 {
                self.visit_ty(name, &structs, &enums, &spans, &mut color, &mut vec![]);
            }
        }
    }

    /// DFS for nominal cycles; reports E0201 on the closing edge.
    /// Nominal types a type depends on (recursive through builtin generics:
    /// indirection through `Vec`/`Option`/`Result` does not exist in 0.1.0 -
    /// references are top-level-only - so cycles through them are unsized).
    fn nominal_deps(ty: &Ty, deps: &mut Vec<(String, Span)>) {
        match ty {
            Ty::Struct(n) | Ty::Enum(n) => deps.push((n.clone(), Span::empty(0))),
            // `Idx<T>` stores a slot+generation, not a `T`: it breaks cycles.
            Ty::Generic { base, .. } if base == "Idx" => {}
            Ty::Generic { args, .. } => {
                for a in args {
                    Self::nominal_deps(a, deps);
                }
            }
            _ => {}
        }
    }

    fn visit_ty(
        &mut self,
        name: &str,
        structs: &HashMap<String, StructDef>,
        enums: &HashMap<String, EnumDef>,
        spans: &HashMap<String, Span>,
        color: &mut HashMap<String, u8>,
        stack: &mut Vec<String>,
    ) {
        color.insert(name.to_string(), 1);
        stack.push(name.to_string());
        let mut deps: Vec<(String, Span)> = vec![];
        if let Some(d) = structs.get(name) {
            for (_, t) in &d.fields {
                Self::nominal_deps(t, &mut deps);
            }
        }
        if let Some(d) = enums.get(name) {
            for (_, ts) in &d.variants {
                for t in ts {
                    Self::nominal_deps(t, &mut deps);
                }
            }
        }
        for (dep, _) in deps {
            match color.get(&dep).copied().unwrap_or(0) {
                0 => self.visit_ty(&dep, structs, enums, spans, color, stack),
                1 => {
                    let mut cycle = stack.clone();
                    cycle.push(dep.clone());
                    let sp = spans.get(&dep).copied().unwrap_or(Span::empty(0));
                    self.err(
                        "E0201",
                        sp,
                        format!(
                            "recursive type `{}` has infinite size (no indirection exists yet)",
                            cycle.join(" -> ")
                        ),
                        Some("remove the cycle; Box/pointer indirection is deferred".into()),
                    );
                }
                _ => {}
            }
        }
        stack.pop();
        color.insert(name.to_string(), 2);
    }

    /// Resolve a binding/parameter type annotation, extracting an optional
    /// compiler-level permission qualifier (`Read<T>` -> `Some(false)`,
    /// `Write<T>` -> `Some(true)`). Returns `(resolved_inner_ty, explicit_write)`.
    fn resolve_binding_ty(&mut self, ty: &Ty, span: Span) -> (Ty, Option<bool>) {
        if let Ty::Generic { base, args } = ty {
            if base == "Read" || base == "Write" {
                let is_write = base == "Write";
                if args.len() != 1 {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "`{}<T>` expects exactly 1 type argument, found {}",
                            base,
                            args.len()
                        ),
                        Some(format!("write `{}<T>` around a single type", base)),
                    );
                    return (Ty::Error, Some(is_write));
                }
                let inner = self.resolve_ty(&args[0], span);
                return (inner, Some(is_write));
            }
        }
        (self.resolve_ty(ty, span), None)
    }

    /// Phase 3: resolve function parameter/return types in place + refresh sigs.
    fn resolve_sigs(&mut self, prog: &mut Program) {
        for f in &mut prog.funs {
            // set_mod borrows self immutably first (bulk borrowck workaround).
            let m = f.module.clone();
            self.set_mod(&m);
            for p in &mut f.params {
                let r = p.ty.clone();
                let (resolved_ty, opt_write) = self.resolve_binding_ty(&r, p.span);
                if m.is_empty()
                    && self.mode == Mode::Exp
                    && opt_write.is_none()
                    && !matches!(resolved_ty, Ty::Reference { .. } | Ty::Error)
                {
                    self.err(
                        "E0201",
                        p.span,
                        format!(
                            "parameter `{}` in `mode exp` requires an explicit `Read<T>` or `Write<T>` permission",
                            p.name
                        ),
                        Some(format!(
                            "write `{}: Read<{}>` or `{}: Write<{}>`",
                            p.name,
                            resolved_ty.name(),
                            p.name,
                            resolved_ty.name()
                        )),
                    );
                }
                p.ty = resolved_ty;
                p.mutable = opt_write.unwrap_or(false);
            }
            let r = f.ret.clone();
            f.ret = self.resolve_ty(&r, f.ret_span);
            if let Some(sig) = self.sigs.get_mut(&f.id) {
                *sig = (
                    f.params.iter().map(|p| p.ty.clone()).collect(),
                    f.ret.clone(),
                );
            }
        }
        // Phase 8 ABI-safety hardening for declarative foreign decls.
        for fd in &mut prog.foreign_decls {
            let m = fd.module.clone();
            self.set_mod(&m);
            if wasm_target()
                && std::env::var_os("CREMONA_WASM_FOREIGN_ARCHIVES").is_none_or(|v| v.is_empty())
            {
                self.err("E0801", fd.name_span, "foreign declarations are not available on wasm32-wasi (no dynamic loading; set CREMONA_WASM_FOREIGN_ARCHIVES to wasm .a archives to static-link them)", None);
            }
            if fd.abi != "C" {
                self.err("E0201", fd.name_span, format!("unsupported foreign ABI `{}` (only \"C\" is supported)", fd.abi), None);
            }
            for p in &mut fd.params {
                let r = p.ty.clone();
                p.ty = self.resolve_ty(&r, p.span);
                if !ty_has_error(&p.ty) && !is_foreign_abi_param_ty(&p.ty) {
                    self.err("E0803", p.span, format!("unsupported foreign parameter type `{}` (supported: Int32, Int64, Float64, Bool, &String)", p.ty.display()), None);
                }
            }
            let r = fd.ret.clone();
            fd.ret = self.resolve_ty(&r, fd.ret_span);
            if !ty_has_error(&fd.ret) && !is_foreign_abi_ret_ty(&fd.ret) {
                self.err("E0803", fd.ret_span, format!("unsupported foreign return type `{}` (supported: Int32, Int64, Float64, Bool, ())", fd.ret.display()), None);
            }
        }
        // Keep the sema copy in sync with resolved types.
        self.foreign_decls = prog.foreign_decls.clone();
    }

    /// Resolve `global` items: declared types first (so initializers can
    /// reference peers), then check each initializer against its type.
    /// This release supports entry-module globals of Copy types only; owned
    /// globals would need clone-on-read/destroy-on-write semantics.
    fn resolve_globals(&mut self, prog: &mut Program) {
        for g in &mut prog.globals {
            let m = g.module.clone();
            self.set_mod(&m);
            if !g.module.is_empty() {
                self.err(
                    "E0201",
                    g.name_span,
                    "globals are only supported in the entry module in this release",
                    Some("move the declaration to the entry file".into()),
                );
                continue;
            }
            let r = g.ty.clone();
            let (resolved_ty, opt_write) = self.resolve_binding_ty(&r, g.name_span);
            if self.mode == Mode::Exp && opt_write.is_none() && !ty_has_error(&resolved_ty) {
                self.err(
                    "E0201",
                    g.name_span,
                    format!(
                        "global `{}` in `mode exp` requires an explicit `Read<T>` or `Write<T>` permission",
                        g.name
                    ),
                    Some(format!(
                        "write `global var {}: Read<{}> = ...` or `Write<{}>`",
                        g.name,
                        resolved_ty.name(),
                        resolved_ty.name()
                    )),
                );
            }
            g.ty = resolved_ty;
            let is_mut = opt_write.unwrap_or(false);
            if ty_has_error(&g.ty) {
                self.globals.insert(
                    g.name.clone(),
                    GlobalInfo {
                        ty: Ty::Error,
                        mutable: is_mut,
                    },
                );
                continue;
            }
            if self.globals.contains_key(&g.name) {
                self.err(
                    "E0401",
                    g.name_span,
                    format!("duplicate global `{}`", g.name),
                    None,
                );
                continue;
            }
            if !is_copy_ty(&g.ty, &self.structs, &self.enums, &self.hooked) {
                self.err(
                    "E0201",
                    g.name_span,
                    format!(
                        "global `{}` must have a copyable type, found {}",
                        g.name,
                        g.ty.name()
                    ),
                    Some(
                        "only Int32/Int64/Float64/Bool globals are supported; pass owned values as parameters"
                            .into(),
                    ),
                );
                self.globals.insert(
                    g.name.clone(),
                    GlobalInfo {
                        ty: Ty::Error,
                        mutable: is_mut,
                    },
                );
                continue;
            }
            self.globals.insert(
                g.name.clone(),
                GlobalInfo {
                    ty: g.ty.clone(),
                    mutable: is_mut,
                },
            );
        }
        for g in &mut prog.globals {
            let m = g.module.clone();
            self.set_mod(&m);
            if !self.globals.contains_key(&g.name) || ty_has_error(&g.ty) {
                continue;
            }
            let saved = self.expected.clone();
            self.expected = Some(g.ty.clone());
            let it = self.check_expr(&g.init);
            self.expected = saved;
            if it != g.ty && !ty_has_error(&it) && !ty_has_error(&g.ty) {
                self.err(
                    "E0201",
                    g.init.span,
                    format!(
                        "global `{}` initializer must be {}, found {}",
                        g.name,
                        g.ty.name(),
                        it.name()
                    ),
                    None,
                );
            }
        }
        self.set_mod("");
    }

    /// Lifetime elision + well-formedness for one signature (0.1.0 rules):
    /// collect top-level borrow lifetimes of params (explicit names or one
    /// fresh elided region per position - unified here as distinct slots);
    /// an elided output lifetime needs exactly one input lifetime, else the
    /// output must name an input lifetime explicitly (E0303). Lifetimes
    /// appearing nowhere in params are undeclared (E0303).
    fn check_lifetimes(&mut self, f: &FunDecl) {
        // Gather input lifetime slots in order.
        let mut inputs: Vec<Option<String>> = vec![];
        for p in &f.params {
            Self::collect_ref_lts(&p.ty, &mut inputs);
        }
        // Declared = explicit names appearing in inputs.
        let declared: Vec<&str> = inputs
            .iter()
            .filter_map(|l| l.as_deref())
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();
        let mut out_lts = vec![];
        Self::collect_ref_lts(&f.ret, &mut out_lts);
        // Every explicit name anywhere must be declared via an input.
        let mut check_name = |lt: &Option<String>, sp: Span| {
            if let Some(n) = lt {
                if !declared.iter().any(|d| *d == n) {
                    self.err(
                        "E0303",
                        sp,
                        format!(
                            "undeclared lifetime `'{}` (lifetimes come from `&` parameters)",
                            n
                        ),
                        None,
                    );
                }
            }
        };
        for p in &f.params {
            Self::each_ref_lt(&p.ty, &mut |lt| check_name(lt, p.span));
        }
        Self::each_ref_lt(&f.ret, &mut |lt| check_name(lt, f.ret_span));
        // Output rule.
        let out_elided = out_lts.iter().any(|l| l.is_none());
        if out_elided {
            // Count DISTINCT input regions: explicit names each count once,
            // and each elided input position counts once.
            let mut distinct = std::collections::HashSet::new();
            let mut n_elided = 0;
            for l in &inputs {
                match l {
                    Some(n) => {
                        distinct.insert(n.clone());
                    }
                    None => n_elided += 1,
                }
            }
            let total = distinct.len() + n_elided;
            if inputs.is_empty() || total != 1 {
                self.err(
                    "E0303",
                    f.ret_span,
                    "elided output lifetime is ambiguous (needs exactly one input lifetime)",
                    Some("name the output lifetime explicitly after one of the inputs".into()),
                );
            }
        }
    }

    /// Top-level borrow lifetimes of a type, in order.
    fn collect_ref_lts(ty: &Ty, out: &mut Vec<Option<String>>) {
        if let Ty::Reference { lifetime, .. } = ty {
            out.push(lifetime.clone());
        }
    }

    /// Visit each top-level borrow lifetime of a type.
    fn each_ref_lt(ty: &Ty, f: &mut impl FnMut(&Option<String>)) {
        if let Ty::Reference { lifetime, .. } = ty {
            f(lifetime);
        }
    }

    /// Whether an expression contains a borrow of a non-`params` root
    /// (dangling if returned).
    fn contains_local_borrow(&self, e: &Expr, params: &std::collections::HashSet<String>) -> bool {
        match &e.kind {
            ExprKind::AddrOf { expr, .. } => match Self::borrow_root(expr) {
                Some(root) => !params.contains(&root),
                None => true, // borrow of temporary: dangling by construction
            },
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Bool(_)
            | ExprKind::Str(_)
            | ExprKind::Var(_) => false,
            ExprKind::Call { args, .. } => {
                args.iter().any(|a| self.contains_local_borrow(a, params))
            }
            ExprKind::AssocCall(call) => call
                .args
                .iter()
                .any(|a| self.contains_local_borrow(a, params)),
            ExprKind::Binary { lhs, rhs, .. } => {
                self.contains_local_borrow(lhs, params) || self.contains_local_borrow(rhs, params)
            }
            ExprKind::Index { base, indices } => {
                self.contains_local_borrow(base, params)
                    || indices
                        .iter()
                        .any(|idx| self.contains_local_borrow(idx, params))
            }
            ExprKind::Unary { expr, .. } => self.contains_local_borrow(expr, params),
            ExprKind::Assign { value, .. } => self.contains_local_borrow(value, params),
            ExprKind::If {
                cond,
                then_b,
                else_b,
            } => {
                self.contains_local_borrow(cond, params)
                    || then_b
                        .stmts
                        .iter()
                        .any(|s| self.stmt_has_local_borrow(s, params))
                    || then_b
                        .tail
                        .as_ref()
                        .map(|t| self.contains_local_borrow(t, params))
                        .unwrap_or(false)
                    || else_b
                        .as_ref()
                        .map(|b| {
                            b.stmts
                                .iter()
                                .any(|s| self.stmt_has_local_borrow(s, params))
                                || b.tail
                                    .as_ref()
                                    .map(|t| self.contains_local_borrow(t, params))
                                    .unwrap_or(false)
                        })
                        .unwrap_or(false)
            }
            ExprKind::Loop { body } => {
                body.stmts
                    .iter()
                    .any(|s| self.stmt_has_local_borrow(s, params))
                    || body
                        .tail
                        .as_ref()
                        .map(|t| self.contains_local_borrow(t, params))
                        .unwrap_or(false)
            }
            ExprKind::Block(b) | ExprKind::UnsafeBlock { body: b, .. } => {
                b.stmts
                    .iter()
                    .any(|s| self.stmt_has_local_borrow(s, params))
                    || b.tail
                        .as_ref()
                        .map(|t| self.contains_local_borrow(t, params))
                        .unwrap_or(false)
            }
            ExprKind::InlineAsm(_) | ExprKind::InlineForeign(_) => false,
            ExprKind::Cast { expr, .. } => self.contains_local_borrow(expr, params),
            ExprKind::AsUnit { expr, .. } => self.contains_local_borrow(expr, params),
            ExprKind::StructLit { fields, .. } => fields
                .iter()
                .any(|(_, _, fe)| self.contains_local_borrow(fe, params)),
            ExprKind::Field { base, .. } => self.contains_local_borrow(base, params),
            ExprKind::OptField { base, .. } => self.contains_local_borrow(base, params),
            ExprKind::Variant { args, .. } => {
                args.iter().any(|a| self.contains_local_borrow(a, params))
            }
            ExprKind::VecMacro { elems } => {
                elems.iter().any(|x| self.contains_local_borrow(x, params))
            }
            ExprKind::VecRepeat { value, .. } => self.contains_local_borrow(value, params),
            ExprKind::Method { receiver, args, .. } => {
                self.contains_local_borrow(receiver, params)
                    || args.iter().any(|a| self.contains_local_borrow(a, params))
            }
            ExprKind::Match { scrutinee, arms } => {
                self.contains_local_borrow(scrutinee, params)
                    || arms.iter().any(|a| {
                        a.guard
                            .as_ref()
                            .map(|g| self.contains_local_borrow(g, params))
                            .unwrap_or(false)
                            || a.body
                                .stmts
                                .iter()
                                .any(|s| self.stmt_has_local_borrow(s, params))
                            || a.body
                                .tail
                                .as_ref()
                                .map(|t| self.contains_local_borrow(t, params))
                                .unwrap_or(false)
                    })
            }
            ExprKind::Try { expr } => self.contains_local_borrow(expr, params),
            ExprKind::RawAddrOf { .. } => false,
        }
    }

    fn stmt_has_local_borrow(&self, s: &Stmt, params: &std::collections::HashSet<String>) -> bool {
        match s {
            Stmt::Var { init, .. } => {
                self.contains_local_borrow(init, params)
            }
            Stmt::Expr { expr, .. } => self.contains_local_borrow(expr, params),
            Stmt::If {
                cond,
                then_b,
                else_b,
                ..
            } => {
                self.contains_local_borrow(cond, params)
                    || then_b
                        .stmts
                        .iter()
                        .any(|x| self.stmt_has_local_borrow(x, params))
                    || else_b
                        .as_ref()
                        .map(|b| {
                            b.stmts
                                .iter()
                                .any(|x| self.stmt_has_local_borrow(x, params))
                        })
                        .unwrap_or(false)
            }
            Stmt::While { cond, body, .. } => {
                self.contains_local_borrow(cond, params)
                    || body
                        .stmts
                        .iter()
                        .any(|x| self.stmt_has_local_borrow(x, params))
            }
            Stmt::Loop { body, .. } => body
                .stmts
                .iter()
                .any(|x| self.stmt_has_local_borrow(x, params)),
            Stmt::For { iter, body, .. } => {
                let h = match iter {
                    ForIter::Range { lo, hi, .. } => {
                        self.contains_local_borrow(lo, params)
                            || self.contains_local_borrow(hi, params)
                    }
                    ForIter::Each { vec } => self.contains_local_borrow(vec, params),
                };
                h || body
                    .stmts
                    .iter()
                    .any(|x| self.stmt_has_local_borrow(x, params))
            }
            Stmt::Break { value, .. } => value
                .as_ref()
                .map(|v| self.contains_local_borrow(v, params))
                .unwrap_or(false),
            Stmt::Continue { .. } => false,
            Stmt::Return { value, .. } => value
                .as_ref()
                .map(|v| self.contains_local_borrow(v, params))
                .unwrap_or(false),
            Stmt::Match {
                scrutinee, arms, ..
            } => {
                self.contains_local_borrow(scrutinee, params)
                    || arms.iter().any(|a| {
                        a.body
                            .stmts
                            .iter()
                            .any(|x| self.stmt_has_local_borrow(x, params))
                    })
            }
            Stmt::LetElse {
                scrutinee, else_b, ..
            } => {
                self.contains_local_borrow(scrutinee, params)
                    || else_b
                        .stmts
                        .iter()
                        .any(|x| self.stmt_has_local_borrow(x, params))
            }
        }
    }

    /// Enforce the `noalloc` compile-time allocation effect contract.
    /// When `cur_noalloc` is active, any operation that allocates on the heap or
    /// reserves new region memory (directly or via a non-`noalloc` callee) is
    /// rejected with `E0703`.
    fn check_alloc_effect(&mut self, span: Span, what: &str) {
        if let Some((fn_name, _)) = self.cur_noalloc.clone() {
            self.err(
                "E0703",
                span,
                format!(
                    "allocation not allowed inside `noalloc` function `{}` ({})",
                    fn_name, what
                ),
                Some("use `BoundedVec<T, N>`, `BoundedString<N>`, or mutate a preallocated buffer via `MutableReference`".into()),
            );
        }
    }

    fn check_fun(&mut self, f: &FunDecl) {
        self.set_mod(&f.module.clone());
        let saved_noalloc = self.cur_noalloc.take();
        if f.noalloc {
            self.cur_noalloc = Some((f.name.clone(), f.noalloc_span.unwrap_or(f.span)));
        }
        let saved_effects = self.cur_effects;
        self.cur_effects = Effects::default();
        let saved_fn_id = self.cur_fn_id.replace(f.id);
        // main signature validation
        if f.name == "main" {
            if !f.params.is_empty() {
                self.err("E0201", f.span, "`main` must take no parameters", None);
            }
            let main_ok = match &f.ret {
                Ty::Unit | Ty::Int32 => true,
                Ty::Generic { base, args } if base == "Result" && args.len() == 2 => {
                    matches!(args[0], Ty::Int32)
                }
                Ty::Generic { base, args } if base == "Option" && args.len() == 1 => {
                    matches!(args[0], Ty::Int32)
                }
                _ => false,
            };
            if !main_ok && !ty_has_error(&f.ret) {
                self.err(
                    "E0201",
                    f.ret_span,
                    format!("`main` must return `()`, `Int32`, `Result<Int32, E>` or `Option<Int32>`; found {}", f.ret.name()),
                    None,
                );
            }
        }
        if matches!(f.ret, Ty::Fn { .. }) {
            self.err(
                "E0801",
                f.ret_span,
                "functions returning function values are not supported; pass named functions as arguments instead",
                None,
            );
        }
        self.fn_ret = f.ret.clone();
        self.fn_params = f.params.iter().map(|p| p.name.clone()).collect();
        // Declared return dimension (for `return` conversion checks).
        let ret_dim = self.eval_unit(&f.ret_unit);
        self.fn_ret_dim = ret_dim.clone();
        self.dims.insert(f.id, ret_dim);
        if f.ret_unit.is_some()
            && !matches!(f.ret, Ty::Int32 | Ty::Int64 | Ty::Float64)
            && !ty_has_error(&f.ret)
        {
            self.err(
                "E0201",
                f.ret_span,
                format!("units apply to numeric types, not {}", f.ret.name()),
                None,
            );
        }
        self.check_lifetimes(f);
        self.locals.push(HashMap::new());
        for p in &f.params {
            let pdim = self.eval_unit(&p.unit);
            if p.unit.is_some()
                && !matches!(p.ty, Ty::Int32 | Ty::Int64 | Ty::Float64)
                && !ty_has_error(&p.ty)
            {
                self.err(
                    "E0201",
                    p.span,
                    format!("units apply to numeric types, not {}", p.ty.name()),
                    None,
                );
            }
            self.locals.last_mut().unwrap().insert(
                p.name.clone(),
                Local {
                    ty: p.ty.clone(),
                    mutable: p.mutable,
                    dim: pdim.clone(),
                    is_param: true,
                                inferred_perm: false,
                },
            );
            self.param_dim_push(f.id, pdim);
        }
        let saved_exp = self.expected.replace(f.ret.clone());
        let (body_ty, flow) = self.check_block(&f.body, &f.ret);
        self.expected = saved_exp;
        // Tail/unit coherence: block type must equal declared return, unless the
        // block diverges (ends in unconditional `return`, which coerces to any type).
        // (`break`/`continue` at top level already errored; only Normal must match.)
        // Exception: `main(): Int32` with a Unit body is exit-status style
        // (script-mode programs without a tail return mean exit 0).
        if matches!(flow, Flow::Normal)
            && !(f.name == "main" && f.ret == Ty::Int32 && body_ty == Ty::Unit)
            && body_ty != f.ret
            && !ty_has_error(&body_ty)
            && !ty_has_error(&f.ret)
        {
            self.err(
                "E0201",
                f.body.span,
                format!(
                    "function `{}` returns {}, but body evaluates to {}",
                    f.name,
                    f.ret.name(),
                    body_ty.name()
                ),
                Some("add `return` with the right type or adjust the return type".into()),
            );
        }
        // Units: tail dimension must match the declared return dimension.
        if matches!(flow, Flow::Normal) && body_ty == f.ret {
            let bdim = self.dim_of(f.body.id);
            if !self.fn_ret_dim.same_dim(&bdim) {
                self.err(
                    "E0201",
                    f.body.span,
                    format!(
                        "function `{}` returns {}, but body evaluates to {}",
                        f.name,
                        self.fn_ret_dim.display(),
                        bdim.display()
                    ),
                    Some("dimensions must agree; convert explicitly".into()),
                );
            }
        }
        self.types.insert(f.id, f.ret.clone());
        // Dangling tails: a function-body tail evaluating to a reference that
        // borrows a non-parameter root escapes its owner (`return &local` is
        // checked in the Return arm; this covers `&local` as the body tail).
        if matches!(f.ret, Ty::Reference { .. }) {
            if let Some(t) = &f.body.tail {
                if self.contains_local_borrow(t, &self.fn_params.clone()) {
                    self.err(
                        "E0303",
                        t.span,
                        "cannot return a reference to a local value (it would dangle)",
                        Some("return an owned value or borrow from a parameter".into()),
                    );
                }
            }
        }
        self.locals.pop();
        if let Some(fid) = self.cur_fn_id {
            self.fn_direct.insert(fid, self.cur_effects);
        }
        self.cur_effects = saved_effects;
        self.cur_fn_id = saved_fn_id;
        self.cur_noalloc = saved_noalloc;
    }

    /// Returns (block type, exit flow). A block ending in unconditional `return`
    /// with no tail diverges and coerces to any expected type. Blocks ending in
    /// `break`/`continue` evaluate to `()` (they only occur inside loop bodies).
    fn check_block(&mut self, b: &Block, ret_ty: &Ty) -> (Ty, Flow) {
        self.locals.push(HashMap::new());
        let saved_exp = self.expected.take();
        let mut flow = Flow::Normal;
        for s in &b.stmts {
            if flow.diverged() {
                self.err(
                    "E0005",
                    stmt_span(s),
                    "unreachable statement after diverging control flow",
                    None,
                );
                break;
            }
            flow = self.check_stmt(s, ret_ty);
        }
        self.expected = saved_exp.clone();
        let tail_ty = match &b.tail {
            Some(e) => {
                if flow.diverged() {
                    self.err(
                        "E0005",
                        e.span,
                        "unreachable tail expression after diverging control flow",
                        None,
                    );
                    Ty::Error
                } else {
                    self.check_expr(e)
                }
            }
            None if matches!(flow, Flow::Return) => ret_ty.clone(),
            None => Ty::Unit,
        };
        self.expected = saved_exp;
        self.types.insert(b.id, tail_ty.clone());
        let bdim = match &b.tail {
            Some(e) => self.dim_of(e.id),
            None => Dim::dimensionless(),
        };
        self.set_dim(b.id, bdim);
        self.locals.pop();
        let out_flow = if b.tail.is_none() { flow } else { Flow::Normal };
        (tail_ty, out_flow)
    }

    /// Returns how the statement exits (Normal, or diverging Return/Break/Continue).
    fn check_stmt(&mut self, s: &Stmt, ret_ty: &Ty) -> Flow {
        match s {
            Stmt::Var {
                id,
                name,
                name_span,
                ty,
                unit,
                init,
                synthetic,
                synthetic_writable,
                span,
            } => {
                let (aty, explicit_write) = match ty.as_ref() {
                    Some(t) => {
                        let (rt, p) = self.resolve_binding_ty(t, *name_span);
                        (Some(rt), p)
                    }
                    None => (None, None),
                };
                if !*synthetic && self.cur_module.is_empty() && self.mode == Mode::Exp {
                    match (&aty, explicit_write) {
                        (None, _) => {
                            self.err(
                                "E0201",
                                *name_span,
                                format!(
                                    "declaration of `{}` in `mode exp` requires an explicit type and permission (`Read<T>` or `Write<T>`)",
                                    name
                                ),
                                Some(format!(
                                    "write `var {}: Read<T> = ...` or `var {}: Write<T> = ...`",
                                    name, name
                                )),
                            );
                        }
                        (Some(inner), None) if !ty_has_error(inner) => {
                            self.err(
                                "E0201",
                                *name_span,
                                format!(
                                    "declaration of `{}` in `mode exp` requires an explicit `Read<T>` or `Write<T>` permission",
                                    name
                                ),
                                Some(format!(
                                    "write `var {}: Read<{}> = ...` or `var {}: Write<{}> = ...`",
                                    name,
                                    inner.name(),
                                    name,
                                    inner.name()
                                )),
                            );
                        }
                        _ => {}
                    }
                }
                let is_mutable = if *synthetic {
                    *synthetic_writable
                } else {
                    explicit_write.unwrap_or(false)
                };
                // Annotated positions feed constructor inference via `expected`.
                // Unannotated bindings inherit the ambient expectation (so
                // desugared temporaries like comprehension accumulators see
                // the outer annotation); an annotation always wins.
                let saved_exp = self.expected.clone();
                if aty.is_some() {
                    self.expected = aty.clone();
                }
                // Constructors (`None`, `Some`/`Ok`/`Err`) check against the
                // annotation when present.
                let it = match self.ctor_use(init) {
                    Some((cn, cargs)) => {
                        self.check_ctor_call(init.id, init.span, &cn, &cargs, aty.as_ref())
                    }
                    None => self.check_expr(init),
                };
                self.expected = saved_exp;
                if it == Ty::Unit {
                    self.err(
                        "E0201",
                        *span,
                        format!("cannot initialize `{}` with a `()` value", name),
                        Some("Unit carries no data; call the function for effects instead".into()),
                    );
                }
                let decl_ty = match aty.as_ref() {
                    Some(t) => {
                        if *t != it && !ty_has_error(t) && !ty_has_error(&it) {
                            self.err(
                                "E0201",
                                *span,
                                format!(
                                    "variable `{}` declared as {}, but initializer is {}",
                                    name,
                                    t.name(),
                                    it.name()
                                ),
                                Some("change the annotation or convert the value".into()),
                            );
                        }
                        t.clone()
                    }
                    None => it.clone(),
                };
                // Record the resolved declared type for codegen (the AST
                // annotation may still hold an unresolved nominal type).
                self.types.insert(*id, decl_ty.clone());
                // Units: declared `@unit` must match the initializer's
                // dimension (literals pin silently; scales convert at
                // codegen); otherwise the binding inherits the
                // initializer's dimension.
                let want = self.eval_unit(unit);
                if unit.is_some()
                    && !matches!(decl_ty, Ty::Int32 | Ty::Int64 | Ty::Float64)
                    && !ty_has_error(&decl_ty)
                {
                    self.err(
                        "E0201",
                        *span,
                        format!("units apply to numeric types, not {}", decl_ty.name()),
                        None,
                    );
                }
                let idim = self.dim_of(init.id);
                let bdim = if unit.is_some() {
                    self.unify_dim(init, &want, *span, &format!("variable `{}`", name));
                    want
                } else {
                    idim
                };
                self.set_dim(*id, bdim.clone());
                if self.locals.last().unwrap().contains_key(name) {
                    self.err(
                        "E0401",
                        *name_span,
                        format!("duplicate local `{}` in the same scope", name),
                        None,
                    );
                } else {
                    if self.locals[..self.locals.len() - 1]
                        .iter()
                        .any(|m| m.contains_key(name))
                    {
                        self.warn(
                            "W1004",
                            *name_span,
                            format!("`{}` shadows an outer binding", name),
                        );
                    }
                    self.locals.last_mut().unwrap().insert(
                        name.clone(),
                        Local {
                            ty: decl_ty.clone(),
                            mutable: is_mutable,
                            dim: bdim,
                            is_param: false,
                                                inferred_perm: aty.is_none(),
                        },
                    );
                }
                Flow::Normal
            }
            Stmt::Expr { id, expr, .. } => {
                let t = self.check_expr(expr);
                // Discarded non-unit values are allowed, EXCEPT method results:
                // `v.push(x);` without assignment would silently lose the update.
                if t != Ty::Unit && !ty_has_error(&t) {
                    if let ExprKind::Method {
                        receiver, method, ..
                    } = &expr.kind
                    {
                        // `keys` and `clone` are pure snapshots. Discarding
                        // them is harmless, and codegen still materializes
                        // them as frame-owned temporaries.
                        let discardable = matches!(
                            self.types.get(&receiver.id),
                            Some(Ty::Generic { base, args })
                                if base == "StringIndex" && args.is_empty()
                        ) && (method == "keys" || method == "clone");
                        if !discardable {
                            self.err(
                                "E0201",
                                expr.span,
                                format!(
                                    "`{}` returns a value; assign it (e.g. `v = v.{}(...)`)",
                                    method, method
                                ),
                                None,
                            );
                        }
                    }
                }
                self.types.insert(*id, Ty::Unit);
                // An Expr stmt that is an assignment isn't divergence.
                Flow::Normal
            }
            Stmt::If {
                id,
                cond,
                then_b,
                else_b,
                ..
            } => {
                let ct = self.check_expr(cond);
                if ct != Ty::Bool && !ty_has_error(&ct) {
                    self.err(
                        "E0201",
                        cond.span,
                        format!("`if` condition must be `Bool`, found {}", ct.name()),
                        None,
                    );
                }
                let (t1, d1) = self.check_block(then_b, ret_ty);
                let (t2, _d2) = match else_b {
                    Some(b) => self.check_block(b, ret_ty),
                    None => (Ty::Unit, Flow::Normal),
                };
                // Statement-if: arms must agree only if both diverge-or-unit; be lenient:
                // if no else, then-branch must be Unit (no stray tail value).
                if else_b.is_none()
                    && matches!(d1, Flow::Normal)
                    && t1 != Ty::Unit
                    && !ty_has_error(&t1)
                {
                    self.err(
                        "E0201", then_b.span,
                        "statement `if` without `else` must have `()` branches; add `else` or use statement form",
                        None,
                    );
                }
                if else_b.is_some() && t1 != t2 {
                    // Block-typed statement if: record Unit; mismatch is only an error in expr position.
                    // Keep lenient here (expression form checks strictly).
                }
                self.types.insert(*id, Ty::Unit);
                Flow::Normal
            }
            Stmt::While { id, cond, body, .. } => {
                let ct = self.check_expr(cond);
                if ct != Ty::Bool && !ty_has_error(&ct) {
                    self.err(
                        "E0201",
                        cond.span,
                        format!("`while` condition must be `Bool`, found {}", ct.name()),
                        None,
                    );
                }
                // Like `loop`/`for`: bodies may `break`/`continue`, so push a
                // loop context (`break v` is still rejected below).
                self.loop_stack.push(LoopCtx {
                    is_expr: false,
                    breaks: vec![],
                    plain_break: false,
                });
                let (bt, bflow) = self.check_block(body, ret_ty);
                let ctx = self.loop_stack.pop().expect("loop stack underflow");
                // `break v` in a statement loop discards the value.
                if !ctx.breaks.is_empty() {
                    self.err(
                        "E0201",
                        body.span,
                        "`break` with a value is only allowed in `loop` used as a value",
                        Some("remove the value or use the `loop` as a tail expression".into()),
                    );
                }
                if matches!(bflow, Flow::Normal) && bt != Ty::Unit && !ty_has_error(&bt) {
                    self.err(
                        "E0201",
                        body.span,
                        "`while` body must evaluate to `()`",
                        None,
                    );
                }
                self.types.insert(*id, Ty::Unit);
                Flow::Normal
            }
            Stmt::For {
                id,
                var,
                var_span,
                iter,
                body,
                ..
            } => {
                // Loop-variable type depends on the iteration form.
                let vt = match iter {
                    ForIter::Range { lo, hi, .. } => {
                        // Pin a bare integer literal bound to the other
                        // bound's type so `0..v.len()` (Int64) is accepted.
                        let saved = self.expected.clone();
                        let lo_lit = matches!(&lo.kind, ExprKind::Int(_));
                        let hi_lit = matches!(&hi.kind, ExprKind::Int(_));
                        let (lt, rt) = if lo_lit && !hi_lit {
                            let rt = self.check_expr(hi);
                            if matches!(rt, Ty::Int32 | Ty::Int64) {
                                self.expected = Some(rt.clone());
                            }
                            let lt = self.check_expr(lo);
                            (lt, rt)
                        } else if hi_lit && !lo_lit {
                            let lt = self.check_expr(lo);
                            if matches!(lt, Ty::Int32 | Ty::Int64) {
                                self.expected = Some(lt.clone());
                            }
                            let rt = self.check_expr(hi);
                            (lt, rt)
                        } else {
                            (self.check_expr(lo), self.check_expr(hi))
                        };
                        self.expected = saved;
                        if (lt != rt || !matches!(lt, Ty::Int32 | Ty::Int64))
                            && !ty_has_error(&lt)
                            && !ty_has_error(&rt)
                        {
                            self.err(
                                "E0201",
                                stmt_span(s),
                                format!(
                                    "`for` bounds must both be the same integer type, found {} and {}",
                                    lt.name(),
                                    rt.name()
                                ),
                                Some("only `Int32`/`Int64` ranges are supported".into()),
                            );
                        }
                        lt
                    }
                    ForIter::Each { vec } => {
                        let wt = self.check_expr(vec);
                        match wt {
                            Ty::Generic { base, args }
                                if (base == "Vec"
                                    || bounded_vec_cap(&base).is_some()
                                    || bounded_region_vec_info(&base).is_some()
                                    || arena_vec_region(&base).is_some())
                                    && args.len() == 1 =>
                            {
                                let elem = args[0].clone();
                                if !is_copy_ty(&elem, &self.structs, &self.enums, &self.hooked) {
                                    self.check_alloc_effect(
                                        vec.span,
                                        "cloning non-Copy elements during `for` iteration",
                                    );
                                }
                                elem
                            }
                            _ => {
                                if !ty_has_error(&wt) {
                                    self.err(
                                        "E0201",
                                        stmt_span(s),
                                        format!(
                                            "`for` without `..` iterates a `Vec<T>`, found {}",
                                            wt.name()
                                        ),
                                        None,
                                    );
                                }
                                if ty_has_error(&wt) {
                                    Ty::Error
                                } else {
                                    Ty::Unit
                                }
                            }
                        }
                    }
                };
                self.loop_stack.push(LoopCtx {
                    is_expr: false,
                    breaks: vec![],
                    plain_break: false,
                });
                self.locals.push(HashMap::new());
                self.locals.last_mut().unwrap().insert(
                    var.clone(),
                    Local {
                        ty: vt.clone(),
                        mutable: false,
                        dim: Dim::dimensionless(),
                        is_param: false,
                                        inferred_perm: false,
                    },
                );
                let _ = var_span;
                let (bt, bflow) = self.check_block(body, ret_ty);
                if matches!(bflow, Flow::Normal) && bt != Ty::Unit && !ty_has_error(&bt) {
                    self.err("E0201", body.span, "`for` body must evaluate to `()`", None);
                }
                self.locals.pop();
                self.loop_stack.pop();
                let _ = var_span;
                self.types.insert(*id, Ty::Unit);
                Flow::Normal
            }
            Stmt::Loop { id, body, .. } => {
                self.loop_stack.push(LoopCtx {
                    is_expr: false,
                    breaks: vec![],
                    plain_break: false,
                });
                let (bt, bflow) = self.check_block(body, ret_ty);
                let ctx = self.loop_stack.pop().expect("loop stack underflow");
                // `break v` in a statement loop discards the value.
                if !ctx.breaks.is_empty() {
                    self.err(
                        "E0201",
                        body.span,
                        "`break` with a value is only allowed in `loop` used as a value",
                        Some("remove the value or use the `loop` as a tail expression".into()),
                    );
                }
                if matches!(bflow, Flow::Normal) && bt != Ty::Unit && !ty_has_error(&bt) {
                    self.err(
                        "E0201",
                        body.span,
                        "`loop` body must evaluate to `()`",
                        None,
                    );
                }
                self.types.insert(*id, Ty::Unit);
                Flow::Normal
            }
            Stmt::Match {
                id,
                scrutinee,
                arms,
                span,
                ..
            } => {
                let _ = self.check_match(scrutinee, arms, *span, ret_ty, false);
                self.types.insert(*id, Ty::Unit);
                Flow::Normal
            }
            Stmt::LetElse {
                id,
                scrutinee,
                pat,
                else_b,
                span,
                ..
            } => {
                // `let PAT = expr else DIVERGING` (B3): pattern bindings
                // join the current scope (no push); the `else` block must
                // diverge (Flow-precise, so nested returns count).
                let st = self.check_expr(scrutinee);
                let sdim = self.dim_of(scrutinee.id);
                let _ = self.check_pat(pat, &st, &sdim, *span);
                let (_et, eflow) = self.check_block(else_b, ret_ty);
                if matches!(eflow, Flow::Normal) {
                    self.err(
                        "E0201",
                        *span,
                        "`let ... else` requires a diverging `else` block",
                        Some("end it with `return`, `break`, or `continue`".into()),
                    );
                }
                self.types.insert(*id, Ty::Unit);
                Flow::Normal
            }
            Stmt::Break { id, value, .. } => {
                if self.loop_stack.is_empty() {
                    self.err("E0005", stmt_span(s), "`break` outside of a loop", None);
                    self.types.insert(*id, Ty::Unit);
                    return Flow::Break;
                }
                // Check the value first (ends any borrow of the loop stack).
                let vt = value.as_ref().map(|v| self.check_expr(v));
                let ctx = self.loop_stack.last_mut().expect("checked above");
                match vt {
                    None => ctx.plain_break = true,
                    Some(t) => {
                        if !ctx.is_expr {
                            self.err(
                                "E0201",
                                stmt_span(s),
                                "`break` with a value is only allowed in `loop` used as a value",
                                None,
                            );
                        } else {
                            ctx.breaks.push(t);
                        }
                    }
                }
                self.types.insert(*id, Ty::Unit);
                Flow::Break
            }
            Stmt::Continue { id, .. } => {
                if self.loop_stack.is_empty() {
                    self.err("E0005", stmt_span(s), "`continue` outside of a loop", None);
                }
                self.types.insert(*id, Ty::Unit);
                Flow::Continue
            }
            Stmt::Return { id, value, .. } => {
                let saved_exp = self.expected.clone();
                self.expected = Some(ret_ty.clone());
                let vt = match value {
                    Some(e) => match self.ctor_use(e) {
                        Some((cn, cargs)) => {
                            let exp = Some(ret_ty.clone());
                            self.check_ctor_call(e.id, e.span, &cn, &cargs, exp.as_ref())
                        }
                        None => self.check_expr(e),
                    },
                    None => Ty::Unit,
                };
                self.expected = saved_exp;
                if vt != *ret_ty && !ty_has_error(&vt) && !ty_has_error(ret_ty) {
                    self.err(
                        "E0201",
                        stmt_span(s),
                        format!(
                            "`return` value is {}, but function returns {}",
                            vt.name(),
                            ret_ty.name()
                        ),
                        None,
                    );
                }
                // Units: returned value must share the declared dimension
                // (literals pin; scales convert silently at codegen).
                if let Some(v) = value {
                    self.unify_dim(v, &self.fn_ret_dim.clone(), stmt_span(s), "`return` value");
                }
                // Dangling references cannot be returned: any borrow of a
                // non-parameter root inside the value escapes its owner.
                if matches!(vt, Ty::Reference { .. }) {
                    if let Some(v) = value {
                        if self.contains_local_borrow(v, &self.fn_params.clone()) {
                            self.err(
                                "E0303",
                                stmt_span(s),
                                "cannot return a reference to a local value (it would dangle)",
                                Some("return an owned value or borrow from a parameter".into()),
                            );
                        }
                    }
                }
                self.types.insert(*id, Ty::Unit);
                Flow::Return
            }
        }
    }

    fn check_expr(&mut self, e: &Expr) -> Ty {
        let ty = match &e.kind {
            ExprKind::Int(v) => {
                match &self.expected {
                    Some(Ty::Int64) => Ty::Int64,
                    Some(Ty::Int32) if *v <= i32::MAX as i64 && *v >= i32::MIN as i64 => Ty::Int32,
                    Some(Ty::Float64) if (*v as f64) as i64 == *v => Ty::Float64,
                    _ => {
                        if *v > i32::MAX as i64 || *v < i32::MIN as i64 {
                            // Unconstrained literal wider than Int32: infer Int64.
                            Ty::Int64
                        } else {
                            Ty::Int32
                        }
                    }
                }
            }
            ExprKind::Float(_) => Ty::Float64,
            ExprKind::Bool(_) => Ty::Bool,
            ExprKind::Str(s) => {
                if let Some(Ty::Generic { base, args }) = &self.expected {
                    if let Some(cap) = bounded_str_cap(base) {
                        if args.is_empty() {
                            let base_owned = base.clone();
                            if s.len() > cap {
                                self.err(
                                    "E0201",
                                    e.span,
                                    format!(
                                        "string literal of {} bytes exceeds `BoundedString<{}>` capacity {}",
                                        s.len(),
                                        cap,
                                        cap
                                    ),
                                    None,
                                );
                            }
                            let bt = Ty::Generic {
                                base: base_owned,
                                args: vec![],
                            };
                            self.record_ty(&bt);
                            return self.insert(e.id, bt);
                        }
                    }
                }
                self.check_alloc_effect(e.span, "constructing heap-allocated `String` literal");
                Ty::Str
            }
            ExprKind::Var(name) => {
                match self.lookup(name) {
                    Some(l) => {
                        let (ty, dim) = (l.ty.clone(), l.dim.clone());
                        self.set_dim(e.id, dim);
                        ty
                    }
                    None if (name == "None" || name == "Missing")
                        && !self.shadowed(name)
                        && matches!(self.expected, Some(Ty::Generic { .. })) =>
                    {
                        let exp = self.expected.clone();
                        self.check_ctor_call(e.id, e.span, name, &[], exp.as_ref())
                    }
                    None if name == "print" || name == "println" => {
                        self.err(
                            "E0401",
                            e.span,
                            format!("`{}` used as a value; it is only callable", name),
                            None,
                        );
                        Ty::Error
                    }
                    None => {
                        // Globals are module-level names; resolve them only
                        // after locals (a local may shadow a global).
                        if let Some(g) = self.globals.get(name).cloned() {
                            self.set_dim(e.id, Dim::dimensionless());
                            g.ty
                        } else if self.fun_name_exists(name) {
                            // Named function as a value: only against an
                            // expected fn type with an exactly-matching
                            // overload signature.
                            let expected_fn = match &self.expected {
                                Some(Ty::Fn { params, ret }) => {
                                    Some((params.clone(), (**ret).clone()))
                                }
                                _ => None,
                            };
                            match expected_fn {
                                Some((fparams, fret)) => {
                                    let matched = self
                                        .resolve_fun(name, fparams.len())
                                        .and_then(|fid| self.sigs.get(&fid).cloned())
                                        .is_some_and(|(pt, rt)| pt == fparams && rt == fret);
                                    if matched {
                                        Ty::Fn {
                                            params: fparams,
                                            ret: Box::new(fret),
                                        }
                                    } else {
                                        self.err(
                                            "E0201",
                                            e.span,
                                            format!(
                                                "function `{}` does not match the expected function type",
                                                name
                                            ),
                                            None,
                                        );
                                        Ty::Error
                                    }
                                }
                                None => {
                                    self.err("E0800", e.span, format!("function `{}` used as a value (first-class functions deferred)", name), None);
                                    Ty::Error
                                }
                            }
                        } else {
                            self.err(
                                "E0401",
                                e.span,
                                format!("unknown variable `{}`", name),
                                Some("declare it with `val`/`var` or check the spelling".into()),
                            );
                            Ty::Error
                        }
                    }
                }
            }
            ExprKind::Call { name, args } => {
                let t = self.check_call(e.id, e.span, name, args);
                self.types.insert(e.id, t.clone());
                t
            }
            ExprKind::AssocCall(call) => {
                let base = &call.base;
                let base_span = &call.base_span;
                let type_args = &call.type_args;
                let method = &call.method;
                let method_span = &call.method_span;
                let args = &call.args;
                if base == "StringIndex" || base == "Map" {
                    if method != "new" {
                        self.err("E0401", *method_span, format!("unknown associated function `{}`", method), Some("available: new".into()));
                        return Ty::Error;
                    }
                    if !args.is_empty() {
                        self.err("E0201", *method_span, format!("`new` takes no arguments, found {}", args.len()), None);
                        return Ty::Error;
                    }
                    let t = if type_args.is_empty() {
                        // Untyped Map::new() keeps legacy StringIndex type.
                        Ty::Generic { base: "StringIndex".to_string(), args: vec![] }
                    } else {
                        // Generic Map<K,V>::new()
                        if type_args.len() != 2 {
                            self.err("E0201", *base_span, format!("`Map` needs exactly two type arguments, found {}", type_args.len()), None);
                            return Ty::Error;
                        }
                        let k = self.resolve_ty(&type_args[0], *base_span);
                        let v = self.resolve_ty(&type_args[1], *base_span);
                        if !matches!(k, Ty::Str | Ty::Int64) {
                            self.err("E0201", *base_span, format!("`Map` keys must be String or Int64, found {}", k.name()), None);
                            return Ty::Error;
                        }
                        if has_ref(&v) {
                            self.err("E0201", *base_span, format!("`Map` value type {} is not supported (no references in generic args)", v.name()), None);
                            return Ty::Error;
                        }
                        Ty::Generic { base: "Map".to_string(), args: vec![k, v] }
                    };
                    self.record_ty(&t);
                    return self.insert(e.id, t);
                } else if base == "ArrayD" || array_rank(base).is_some() {
                    if type_args.len() != 1 {
                        self.err(
                            "E0201",
                            *base_span,
                            format!(
                                "array type needs exactly one type argument, found {}",
                                type_args.len()
                            ),
                            None,
                        );
                        return Ty::Error;
                    }
                    let elem = self.resolve_ty(&type_args[0], *base_span);
                    if ty_has_error(&elem) {
                        return Ty::Error;
                    }
                    let shape_ty = Ty::Generic {
                        base: "Vec".to_string(),
                        args: vec![Ty::Int64],
                    };
                    self.record_vec_inst(&Ty::Int64);
                    let array_ty = Ty::Generic {
                        base: base.clone(),
                        args: vec![elem.clone()],
                    };
                    let t = match method.as_str() {
                        "from_vec" => {
                            if args.len() != 2 {
                                self.err(
                                    "E0201",
                                    *method_span,
                                    format!(
                                        "`from_vec` takes exactly 2 arguments, found {}",
                                        args.len()
                                    ),
                                    None,
                                );
                                self.record_ty(&array_ty);
                                return array_ty;
                            }
                            let saved = self.expected.replace(shape_ty.clone());
                            let st = self.check_expr(&args[0]);
                            self.expected = saved;
                            if st != shape_ty && !ty_has_error(&st) {
                                self.err(
                                    "E0201",
                                    args[0].span,
                                    format!(
                                        "`from_vec` expects {} for the shape, found {}",
                                        shape_ty.name(),
                                        st.name()
                                    ),
                                    None,
                                );
                            }
                            let data_ty = Ty::Generic {
                                base: "Vec".to_string(),
                                args: vec![elem.clone()],
                            };
                            self.record_vec_inst(&elem);
                            let saved = self.expected.replace(data_ty.clone());
                            let dt = self.check_expr(&args[1]);
                            self.expected = saved;
                            if dt != data_ty && !ty_has_error(&dt) {
                                self.err(
                                    "E0201",
                                    args[1].span,
                                    format!(
                                        "`from_vec` expects {} for the data, found {}",
                                        data_ty.name(),
                                        dt.name()
                                    ),
                                    None,
                                );
                            }
                            self.record_ty(&array_ty);
                            array_ty
                        }
                        "filled" => {
                            if args.len() != 2 {
                                self.err(
                                    "E0201",
                                    *method_span,
                                    format!(
                                        "`filled` takes exactly 2 arguments, found {}",
                                        args.len()
                                    ),
                                    None,
                                );
                                self.record_ty(&array_ty);
                                return array_ty;
                            }
                            let saved = self.expected.replace(shape_ty.clone());
                            let st = self.check_expr(&args[0]);
                            self.expected = saved;
                            if st != shape_ty && !ty_has_error(&st) {
                                self.err(
                                    "E0201",
                                    args[0].span,
                                    format!(
                                        "`filled` expects {} for the shape, found {}",
                                        shape_ty.name(),
                                        st.name()
                                    ),
                                    None,
                                );
                            }
                            let saved = self.expected.replace(elem.clone());
                            let vt = self.check_expr(&args[1]);
                            self.expected = saved;
                            if vt != elem && !ty_has_error(&vt) && !ty_has_error(&elem) {
                                self.err(
                                    "E0201",
                                    args[1].span,
                                    format!(
                                        "`filled` expects {} for the value, found {}",
                                        elem.name(),
                                        vt.name()
                                    ),
                                    None,
                                );
                            }
                            self.record_ty(&array_ty);
                            array_ty
                        }
                        "zeros" => {
                            if args.len() != 1 {
                                self.err(
                                    "E0201",
                                    *method_span,
                                    format!(
                                        "`zeros` takes exactly 1 argument, found {}",
                                        args.len()
                                    ),
                                    None,
                                );
                                self.record_ty(&array_ty);
                                return array_ty;
                            }
                            let saved = self.expected.replace(shape_ty.clone());
                            let st = self.check_expr(&args[0]);
                            self.expected = saved;
                            if st != shape_ty && !ty_has_error(&st) {
                                self.err(
                                    "E0201",
                                    args[0].span,
                                    format!(
                                        "`zeros` expects {} for the shape, found {}",
                                        shape_ty.name(),
                                        st.name()
                                    ),
                                    None,
                                );
                            }
                            if !matches!(elem, Ty::Float64 | Ty::Int32 | Ty::Int64)
                                && !ty_has_error(&elem)
                            {
                                self.err(
                                    "E0201",
                                    *base_span,
                                    format!(
                                        "`zeros` needs a numeric element type, found {}",
                                        elem.name()
                                    ),
                                    None,
                                );
                            }
                            self.record_ty(&array_ty);
                            array_ty
                        }
                        _ => {
                            self.err(
                                "E0401",
                                *method_span,
                                format!("unknown associated function `{}`", method),
                                Some("available: from_vec, filled, zeros".into()),
                            );
                            Ty::Error
                        }
                    };
                    self.insert(e.id, t.clone());
                    return t;
                } else if base == "F64x4" || base == "I32x8" {
                    let simd = Ty::Generic { base: base.clone(), args: vec![] };
                    if method != "splat" {
                        self.err("E0401", *method_span, format!("unknown associated function `{}::{}`", base, method), Some("available: splat".into()));
                        return Ty::Error;
                    }
                    if args.len() != 1 {
                        self.err("E0201", *method_span, format!("`{}::splat` takes exactly 1 argument", base), None);
                        return simd;
                    }
                    let at = self.check_expr(&args[0]);
                    let want = if base == "F64x4" { Ty::Float64 } else { Ty::Int32 };
                    if at != want && !ty_has_error(&at) {
                        self.err("E0201", args[0].span, format!("`{}::splat` expects {}, found {}", base, want.name(), at.name()), None);
                    }
                    self.insert(e.id, simd.clone());
                    return simd;
                } else if base == "Pair" {
                    if method == "get2" {
                        if args.len() != 3 {
                            self.err("E0201", *method_span, "`Pair::get2` takes exactly 3 arguments", None);
                            return Ty::Error;
                        }
                        let vt = self.check_expr(&args[0]);
                        self.check_expr(&args[1]);
                        self.check_expr(&args[2]);
                        let elem = match &vt {
                            Ty::Reference { inner, .. } => match inner.as_ref() {
                                Ty::Generic { base, args } if base == "Vec" && args.len() == 1 => args[0].clone(),
                                _ => Ty::Unit,
                            },
                            Ty::Generic { base, args } if base == "Vec" && args.len() == 1 => args[0].clone(),
                            _ => Ty::Unit,
                        };
                        let pair = Ty::Generic { base: "Pair".to_string(), args: vec![elem.clone()] };
                        self.record_ty(&pair);
                        let opt = Ty::Generic { base: "Option".to_string(), args: vec![pair] };
                        self.record_ty(&opt);
                        self.insert(e.id, opt.clone());
                        return opt;
                    }
                    if method != "new" {
                        self.err("E0401", *method_span, format!("unknown associated function `Pair::{}`", method), Some("available: new".into()));
                        return Ty::Error;
                    }
                    if args.len() != 2 {
                        self.err("E0201", *method_span, "`Pair::new` takes exactly 2 arguments", None);
                        return Ty::Error;
                    }
                    let a0 = self.check_expr(&args[0]);
                    let a1 = self.check_expr(&args[1]);
                    let elem = if !ty_has_error(&a0) { a0.clone() } else { a1.clone() };
                    if a0 != elem && !ty_has_error(&a0) && !ty_has_error(&elem) {
                        self.err("E0201", args[0].span, format!("`Pair::new` needs two equal types, found {} and {}", a0.name(), a1.name()), None);
                    }
                    if a1 != elem && !ty_has_error(&a1) && !ty_has_error(&elem) {
                        self.err("E0201", args[1].span, format!("`Pair::new` needs two equal types, found {} and {}", a0.name(), a1.name()), None);
                    }
                    let t = Ty::Generic { base: "Pair".to_string(), args: vec![elem] };
                    self.record_ty(&t);
                    self.insert(e.id, t.clone());
                    return t;
                } else if base == "Bytes" {
                    if method != "from_string" && method != "from_vec" {
                        self.err("E0401", *method_span, format!("unknown associated function `Bytes::{}`", method), Some("available: from_string, from_vec".into()));
                        return Ty::Error;
                    }
                    if !type_args.is_empty() {
                        self.err("E0201", *base_span, "`Bytes` takes no type arguments", None);
                    }
                    if args.len() != 1 {
                        self.err("E0201", *method_span, format!("`Bytes::{}` takes exactly 1 argument", method), None);
                        return Ty::Generic { base: "Bytes".to_string(), args: vec![] };
                    }
                    let at = self.check_expr(&args[0]);
                    if method == "from_string" {
                        if at != Ty::Str && !ty_has_error(&at) {
                            self.err("E0201", args[0].span, format!("`Bytes::from_string` expects a String, found {}", at.name()), None);
                        }
                    } else {
                        let want = Ty::Generic { base: "Vec".to_string(), args: vec![Ty::Int64] };
                        let ok = matches!(&at, Ty::Reference { inner, .. } if **inner == want) || at == want;
                        if !ok && !ty_has_error(&at) {
                            self.err("E0201", args[0].span, format!("`Bytes::from_vec` expects &Vec<Int64>, found {}", at.name()), Some("pass `&v`".into()));
                        }
                    }
                    let t = Ty::Generic { base: "Bytes".to_string(), args: vec![] };
                    self.insert(e.id, t.clone());
                    return t;
                } else if base == "Arena" {
                    self.check_alloc_effect(e.span, "constructing `Arena`");
                    // `Arena<T>::new()`.
                    if method != "new" {
                        self.err(
                            "E0401",
                            *method_span,
                            format!("unknown associated function `Arena::{}`", method),
                            Some("available: new".into()),
                        );
                        return Ty::Error;
                    }
                    if !args.is_empty() {
                        self.err(
                            "E0201",
                            *method_span,
                            "`Arena::new` takes no arguments",
                            None,
                        );
                    }
                    if type_args.len() != 1 {
                        self.err(
                            "E0201",
                            *base_span,
                            format!(
                                "`Arena` needs exactly one type argument, found {}",
                                type_args.len()
                            ),
                            None,
                        );
                        return Ty::Error;
                    }
                    let elem = self.resolve_ty(&type_args[0], *base_span);
                    let t = Ty::Generic {
                        base: "Arena".to_string(),
                        args: vec![elem.clone()],
                    };
                    // get() is always emitted for Arena<T>, so Option<T> must exist.
                    self.record_ty(&Ty::Generic {
                        base: "Option".to_string(),
                        args: vec![elem],
                    });
                    self.record_ty(&t);
                    self.insert(e.id, t.clone());
                    return t;
                } else if base == "String" {
                    // Phase 4: `String::from_bytes(&Bytes) -> Result<String,String>`
                    // validates UTF-8; never constructs an invalid String.
                    if method != "from_bytes" {
                        self.err(
                            "E0401",
                            *method_span,
                            format!("unknown associated function `String::{}`", method),
                            Some("available: from_bytes".into()),
                        );
                        return Ty::Error;
                    }
                    if !type_args.is_empty() {
                        self.err("E0201", *base_span, "`String` takes no type arguments", None);
                    }
                    if args.len() != 1 {
                        self.err("E0201", *method_span, "`String::from_bytes` takes exactly 1 argument", None);
                    } else {
                        let at = self.check_expr(&args[0]);
                        let bytes_ty = Ty::Generic { base: "Bytes".to_string(), args: vec![] };
                        let ok = matches!(&at, Ty::Reference { inner, .. } if **inner == bytes_ty)
                            || at == bytes_ty;
                        if !ok && !ty_has_error(&at) {
                            self.err(
                                "E0201",
                                args[0].span,
                                format!("`String::from_bytes` expects &Bytes, found {}", at.name()),
                                Some("pass `&b`".into()),
                            );
                        }
                    }
                    let t = Ty::Generic {
                        base: "Result".to_string(),
                        args: vec![Ty::Str, Ty::Str],
                    };
                    self.record_ty(&t);
                    self.insert(e.id, t.clone());
                    return t;
                } else if let Some(cap) = bounded_vec_cap(&base) {
                    if method != "new" {
                        self.err(
                            "E0401",
                            *method_span,
                            format!("unknown associated function `{}`", method),
                            Some("available: new".into()),
                        );
                        return Ty::Error;
                    }
                    if type_args.len() != 1 {
                        self.err(
                            "E0201",
                            *base_span,
                            format!(
                                "`BoundedVec` needs 1 type argument and 1 capacity, found {} type arguments",
                                type_args.len()
                            ),
                            None,
                        );
                        return Ty::Error;
                    }
                    if !args.is_empty() {
                        self.err("E0201", *method_span, "`BoundedVec::new` takes no arguments", None);
                    }
                    let elem = self.resolve_ty(&type_args[0], *base_span);
                    let t = Ty::Generic {
                        base: format!("BoundedVec{}", cap),
                        args: vec![elem],
                    };
                    self.record_ty(&t);
                    self.insert(e.id, t.clone());
                    return t;
                } else if let Some(cap) = bounded_str_cap(&base) {
                    if !type_args.is_empty() {
                        self.err("E0201", *base_span, "`BoundedString` takes only a capacity argument", None);
                    }
                    let bstr_ty = Ty::Generic {
                        base: format!("BoundedString{}", cap),
                        args: vec![],
                    };
                    self.record_ty(&bstr_ty);
                    match method.as_str() {
                        "new" => {
                            if !args.is_empty() {
                                self.err("E0201", *method_span, "`BoundedString::new` takes no arguments", None);
                            }
                            self.insert(e.id, bstr_ty.clone());
                            return bstr_ty;
                        }
                        "from_str" => {
                            if args.len() != 1 {
                                self.err("E0201", *method_span, "`BoundedString::from_str` takes 1 argument", None);
                            } else {
                                let at = self.check_expr(&args[0]);
                                let ok = matches!(&at, Ty::Reference { inner, .. } if **inner == Ty::Str)
                                    || at == Ty::Str;
                                if !ok && !ty_has_error(&at) {
                                    self.err(
                                        "E0201",
                                        args[0].span,
                                        format!("`BoundedString::from_str` expects Reference<String> or String, found {}", at.name()),
                                        None,
                                    );
                                }
                            }
                            let res = Ty::Generic {
                                base: "Result".to_string(),
                                args: vec![bstr_ty, Ty::Str],
                            };
                            self.record_ty(&res);
                            self.insert(e.id, res.clone());
                            return res;
                        }
                        _ => {
                            self.err(
                                "E0401",
                                *method_span,
                                format!("unknown associated function `BoundedString<{}>::{}`", cap, method),
                                Some("available: new, from_str".into()),
                            );
                            return Ty::Error;
                        }
                    }
                } else if let Some((cap, region)) = bounded_region_vec_info(&base) {
                    if !self.regions.contains_key(region) {
                        self.err(
                            "E0201",
                            *base_span,
                            format!("unknown allocation region `{}`", region),
                            Some(format!("declare `region {};` at top level", region)),
                        );
                        return Ty::Error;
                    }
                    self.check_alloc_effect(e.span, &format!("preallocating in region `{}`", region));
                    if method != "new" {
                        self.err(
                            "E0401",
                            *method_span,
                            format!("unknown associated function `{}`", method),
                            Some("available: new".into()),
                        );
                        return Ty::Error;
                    }
                    if type_args.len() != 1 {
                        self.err(
                            "E0201",
                            *base_span,
                            "`Vec<T, Capacity<N>, Region>` needs 1 element type".to_string(),
                            None,
                        );
                        return Ty::Error;
                    }
                    if !args.is_empty() {
                        self.err("E0201", *method_span, "`new` takes no arguments", None);
                    }
                    let elem = self.resolve_ty(&type_args[0], *base_span);
                    let t = Ty::Generic {
                        base: format!("BoundedRegionVec_{}_{}", cap, region),
                        args: vec![elem],
                    };
                    self.record_ty(&t);
                    self.insert(e.id, t.clone());
                    return t;
                } else if let Some(region) = arena_vec_region(&base) {
                    if !self.regions.contains_key(region) {
                        self.err(
                            "E0201",
                            *base_span,
                            format!("unknown allocation region `{}`", region),
                            Some(format!("declare `region {};` at top level", region)),
                        );
                        return Ty::Error;
                    }
                    self.check_alloc_effect(e.span, &format!("allocating in region `{}`", region));
                    if type_args.len() != 1 {
                        self.err("E0201", *base_span, "`Vec<T, Region>` needs 1 element type", None);
                        return Ty::Error;
                    }
                    match method.as_str() {
                        "new" => {
                            if !args.is_empty() {
                                self.err("E0201", *method_span, "`new` takes no arguments", None);
                            }
                        }
                        "with_capacity" => {
                            if args.len() != 1 {
                                self.err("E0201", *method_span, "`with_capacity` takes 1 argument", None);
                            } else {
                                let at = self.check_expr(&args[0]);
                                if !matches!(at, Ty::Int32 | Ty::Int64) && !ty_has_error(&at) {
                                    self.err("E0201", args[0].span, format!("`with_capacity` expects integer, found {}", at.name()), None);
                                }
                            }
                        }
                        _ => {
                            self.err("E0401", *method_span, format!("unknown associated function `{}`", method), Some("available: new, with_capacity".into()));
                            return Ty::Error;
                        }
                    }
                    let elem = self.resolve_ty(&type_args[0], *base_span);
                    let t = Ty::Generic {
                        base: format!("ArenaVec_{}", region),
                        args: vec![elem],
                    };
                    self.record_ty(&t);
                    self.insert(e.id, t.clone());
                    return t;
                } else if base != "Vec" {
                    self.err(
                        "E0401",
                        *base_span,
                        format!("associated call `{}` is not supported", base),
                        Some(
                            "only `Vec<T>::with_capacity(n)` and array `from_vec`/`filled`/`zeros` are available"
                                .into(),
                        ),
                    );
                    return Ty::Error;
                }
                if type_args.len() != 1 {
                    self.err(
                        "E0201",
                        *base_span,
                        format!(
                            "`Vec` needs exactly one type argument, found {}",
                            type_args.len()
                        ),
                        None,
                    );
                    return Ty::Error;
                }
                if method == "from_bytes_le" {
                    // Phase 4.3: `Vec<T>::from_bytes_le(&Bytes)`.
                    let elem = if type_args.len() == 1 { type_args[0].clone() } else { Ty::Error };
                    if !matches!(elem, Ty::Int32 | Ty::Int64 | Ty::Float64) {
                        self.err(
                            "E0201",
                            *base_span,
                            format!("`Vec::from_bytes_le` needs a numeric element type, found Vec<{}>", elem.name()),
                            None,
                        );
                        return Ty::Error;
                    }
                    if args.len() != 1 {
                        self.err("E0201", *method_span, "`Vec::from_bytes_le` takes exactly 1 argument", None);
                    } else {
                        let at = self.check_expr(&args[0]);
                        let bytes_ty = Ty::Generic { base: "Bytes".to_string(), args: vec![] };
                        let ok = matches!(&at, Ty::Reference { inner, .. } if **inner == bytes_ty)
                            || at == bytes_ty;
                        if !ok && !ty_has_error(&at) {
                            self.err(
                                "E0201",
                                args[0].span,
                                format!("`Vec::from_bytes_le` expects &Bytes, found {}", at.name()),
                                Some("pass `&b`".into()),
                            );
                        }
                    }
                    let vec_ty = Ty::Generic { base: "Vec".to_string(), args: vec![elem] };
                    self.record_ty(&vec_ty);
                    let t = Ty::Generic {
                        base: "Result".to_string(),
                        args: vec![vec_ty, Ty::Str],
                    };
                    self.record_ty(&t);
                    self.insert(e.id, t.clone());
                    return t;
                }
                if method != "with_capacity" {
                    self.err(
                        "E0401",
                        *method_span,
                        format!("unknown associated function `Vec::{}`", method),
                        Some("available: with_capacity, from_bytes_le".into()),
                    );
                    return Ty::Error;
                }
                if args.len() != 1 {
                    self.err(
                        "E0201",
                        *method_span,
                        "`Vec::with_capacity` takes exactly 1 argument",
                        None,
                    );
                } else {
                    let at = self.check_expr(&args[0]);
                    if !matches!(at, Ty::Int32 | Ty::Int64) && !ty_has_error(&at) {
                        self.err(
                            "E0201",
                            args[0].span,
                            format!(
                                "`Vec::with_capacity` expects an integer count, found {}",
                                at.name()
                            ),
                            None,
                        );
                    }
                }
                let elem = type_args[0].clone();
                self.check_alloc_effect(e.span, "`Vec::with_capacity` heap allocation");
                self.record_vec_inst(&elem);
                let t = Ty::Generic {
                    base: "Vec".to_string(),
                    args: vec![elem],
                };
                self.insert(e.id, t.clone());
                t
            }
            ExprKind::Binary { op, lhs, rhs } => {
                // Comparisons infer a literal operand from the other side so
                // `k < 3` with `k: Int64` does not require `3 as Int64`.
                let is_cmp = matches!(
                    op,
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                );
                let (lt, rt) = if is_cmp {
                    let saved_exp = self.expected.take();
                    let lhs_lit = matches!(lhs.kind, ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Str(_));
                    let rhs_lit = matches!(rhs.kind, ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Str(_));
                    let pair = if lhs_lit && !rhs_lit {
                        let rt = self.check_expr(rhs);
                        let saved = self.expected.replace(rt.clone());
                        let lt = self.check_expr(lhs);
                        self.expected = saved;
                        (lt, rt)
                    } else {
                        let lt = self.check_expr(lhs);
                        let saved = self.expected.replace(lt.clone());
                        let rt = self.check_expr(rhs);
                        self.expected = saved;
                        (lt, rt)
                    };
                    self.expected = saved_exp;
                    pair
                } else {
                    (self.check_expr(lhs), self.check_expr(rhs))
                };
                let ld = self.dim_of(lhs.id);
                let rd = self.dim_of(rhs.id);
                self.check_binary(BinCheck {
                    id: e.id,
                    span: e.span,
                    op: *op,
                    lt: &lt,
                    rt: &rt,
                    ld: &ld,
                    rd: &rd,
                    lhs: Some(lhs.as_ref()),
                    rhs: Some(rhs.as_ref()),
                })
            }
            ExprKind::Unary { op, expr } => {
                let t = self.check_expr(expr);
                if ty_has_error(&t) {
                    return Ty::Error;
                }
                // Negation and dereference preserve dimensions.
                let d = self.dim_of(expr.id);
                match op {
                    UnOp::Neg => match t {
                        Ty::Int32 | Ty::Int64 | Ty::Float64 => {
                            self.set_dim(e.id, d);
                            t
                        }
                        _ => {
                            self.err(
                                "E0201",
                                e.span,
                                format!("unary `-` needs a number, found {}", t.name()),
                                None,
                            );
                            Ty::Int32
                        }
                    },
                    UnOp::Not => {
                        if t != Ty::Bool {
                            self.err(
                                "E0201",
                                e.span,
                                format!("`!` needs `Bool`, found {}", t.name()),
                                None,
                            );
                        }
                        Ty::Bool
                    }
                    UnOp::Deref => match t {
                        Ty::Reference { inner, .. } | Ty::Pointer { inner } => {
                            let d = self.dim_of(expr.id);
                            self.set_dim(e.id, d);
                            *inner.clone()
                        }
                        _ => {
                            if ty_has_error(&t) {
                                return Ty::Error;
                            }
                            self.err(
                                "E0201",
                                e.span,
                                format!("cannot dereference {}", t.name()),
                                None,
                            );
                            Ty::Error
                        }
                    },
                }
            }
            ExprKind::Assign { target, op, value } => {
                // Only an outermost index carries a bounds check: an index
                // under Field/Deref (e.g. `(*a)[t].red = v`) would reach
                // codegen addressing without one, so reject it here with
                // the same E0201 as index-under-index (bind the element
                // first). Index-under-Index is rejected inside check_place.
                if !matches!(target, Place::Index { .. }) && Self::place_has_index(target) {
                    self.err(
                        "E0201",
                        target.span(),
                        "nested index assignment is not supported (bind the inner element first)",
                        None,
                    );
                    return self.insert(e.id, Ty::Unit);
                }
                // Resolve the place: (place type, mutable?).
                match self.check_place(target) {
                    None => Ty::Unit,
                    Some((pt, mut mutable, pdim)) => {
                        // Boundary inference: assigning to a plain local
                        // upgrades it to Write (params/globals stay strict).
                        if !mutable {
                            if let Some(root) = Self::place_root_var(target) {
                                for scope in self.locals.iter_mut().rev() {
                                    if let Some(l) = scope.get_mut(root) {
                                        if !l.is_param && l.inferred_perm {
                                            l.mutable = true;
                                            mutable = true;
                                        }
                                        break;
                                    }
                                }
                            }
                        }
                        if !mutable {
                            let help = if let Some(root_name) = Self::place_root_var(target) {
                                let rty = self.lookup(root_name).map(|l| l.ty.name()).or_else(|| {
                                    self.globals.get(root_name).map(|g| g.ty.name())
                                });
                                match rty {
                                    Some(tn) if !tn.contains('<') || !tn.starts_with('<') => {
                                        format!(
                                            "declare `{}` as `Write<{}>`, e.g. `var {}: Write<{}> = ...`",
                                            root_name, tn, root_name, tn
                                        )
                                    }
                                    _ => "declare the binding as `Write<T>` (e.g. `var x: Write<T> = ...`) or use `&mut`".into(),
                                }
                            } else {
                                "declare the binding as `Write<T>` (e.g. `var x: Write<T> = ...`) or use `&mut`".into()
                            };
                            self.err(
                                "E0205",
                                e.span,
                                "cannot assign to `Read<T>` binding or through shared (`&`) reference",
                                Some(help),
                            );
                        }
                        // Plain assignment resolves the place first and gives
                        // its type to the value, so `st.max_order = 6` can pick
                        // Int64 without a source cast. Compound assignments keep
                        // the ambient expectation (the operator supplies context).
                        let vt = if *op == AssignOp::Set {
                            match self.ctor_use(value) {
                                Some((cn, cargs)) => {
                                    self.check_ctor_call(value.id, value.span, &cn, &cargs, Some(&pt))
                                }
                                None => {
                                    let saved_exp = self.expected.replace(pt.clone());
                                    let t = self.check_expr(value);
                                    self.expected = saved_exp;
                                    t
                                }
                            }
                        } else {
                            self.check_expr(value)
                        };
                        // Units: `Set` unifies the value with the place
                        // (literals pin; scales convert at codegen).
                        // Compound ops check dimensions per-operator below.
                        if *op == AssignOp::Set {
                            self.unify_dim(value, &pdim, e.span, "cannot assign");
                        }
                        self.set_dim(e.id, pdim.clone());
                        if *op == AssignOp::Set {
                            if pt != vt && !ty_has_error(&pt) && !ty_has_error(&vt) {
                                self.err(
                                    "E0201",
                                    e.span,
                                    format!(
                                        "cannot assign {} to place of type {}",
                                        vt.name(),
                                        pt.name()
                                    ),
                                    None,
                                );
                            }
                        } else {
                            // compound: numeric only, same-type, same dimension.
                            // `*=`/`/=` compose dimensions, which would change
                            // the place's dimension - so factors must be
                            // dimensionless (codegen cannot retype the slot).
                            if matches!(op, AssignOp::Mul | AssignOp::Div) {
                                let vdim = self.dim_of(value.id);
                                if !vdim.is_dimensionless() {
                                    self.err(
                                        "E0201",
                                        e.span,
                                        format!(
                                            "compound `{}` needs a dimensionless factor, found {}",
                                            if *op == AssignOp::Mul { "*=" } else { "/=" },
                                            vdim.display()
                                        ),
                                        Some("dimensions must agree; convert explicitly".into()),
                                    );
                                }
                            }
                            let vdim = self.dim_of(value.id);
                            let res = self.check_binary(BinCheck {
                                id: e.id,
                                span: e.span,
                                op: match op {
                                    AssignOp::Add => BinOp::Add,
                                    AssignOp::Sub => BinOp::Sub,
                                    AssignOp::Mul => BinOp::Mul,
                                    AssignOp::Div => BinOp::Div,
                                    _ => BinOp::Rem,
                                },
                                lt: &pt,
                                rt: &vt,
                                ld: &pdim,
                                rd: &vdim,
                                lhs: None,
                                rhs: Some(value.as_ref()),
                            });
                            if res != pt && !ty_has_error(&res) && !ty_has_error(&pt) {
                                self.err(
                                    "E0201",
                                    e.span,
                                    "compound assignment changes place type",
                                    None,
                                );
                            }
                            // The place keeps its dimension regardless of what
                            // the operator composed (Mul/Div factors above are
                            // dimensionless, so this is identity for them).
                            self.set_dim(e.id, pdim.clone());
                        }
                        Ty::Unit
                    }
                }
            }
            ExprKind::If {
                cond,
                then_b,
                else_b,
            } => {
                let saved_exp = self.expected.take();
                let ct = self.check_expr(cond);
                if ct != Ty::Bool && !ty_has_error(&ct) {
                    self.err(
                        "E0201",
                        cond.span,
                        format!("`if` condition must be `Bool`, found {}", ct.name()),
                        None,
                    );
                }
                // Expression-if: else required.
                let els = match else_b {
                    Some(b) => b,
                    None => {
                        self.err(
                            "E0201",
                            e.span,
                            "`if` used as a value requires `else`",
                            Some("add an `else` branch".into()),
                        );
                        // still check then-branch for error cascade reduction
                        self.check_block(then_b, &Ty::Unit);
                        self.expected = saved_exp;
                        return self.insert(e.id, Ty::Error);
                    }
                };
                // Check arms in a scratch Unit-return context? Arms must not contain bare `return`
                // mismatches - reuse enclosing? We don't track enclosing ret here; approximate:
                self.expected = saved_exp.clone();
                let (t1, d1) = self.check_block_expr(then_b);
                self.expected = saved_exp.clone();
                let (t2, d2) = self.check_block_expr(els);
                self.expected = saved_exp;
                let dim1 = self.dim_of(then_b.id);
                let dim2 = self.dim_of(els.id);
                match (d1, d2) {
                    (true, true) => Ty::Unit, // both diverge: whole if diverges (Unit here)
                    (true, false) => {
                        self.set_dim(e.id, dim2.clone());
                        t2
                    }
                    (false, true) => {
                        self.set_dim(e.id, dim1.clone());
                        t1
                    }
                    (false, false) => {
                        if t1 != t2 && !ty_has_error(&t1) && !ty_has_error(&t2) {
                            self.err(
                                "E0201",
                                e.span,
                                format!("`if` branches disagree: {} vs {}", t1.name(), t2.name()),
                                None,
                            );
                            Ty::Error
                        } else if ty_has_error(&t1) || ty_has_error(&t2) {
                            Ty::Error
                        } else {
                            // Units: branches must share the dimension
                            // (literals pin); the first arm's scale wins
                            // (codegen converts).
                            let dim1 = self.dim_of(then_b.id);
                            match &els.tail {
                                Some(t) => self.unify_dim(t, &dim1, e.span, "`if` branch"),
                                None => {
                                    if !dim1.is_dimensionless() {
                                        self.err(
                                            "E0201",
                                            e.span,
                                            format!(
                                                "`if` branches disagree in dimension: {} vs 1",
                                                dim1.display()
                                            ),
                                            Some(
                                                "dimensions must agree; convert explicitly".into(),
                                            ),
                                        );
                                    }
                                }
                            }
                            self.set_dim(e.id, dim1.clone());
                            t1
                        }
                    }
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                let (t, d) = self.check_match(scrutinee, arms, e.span, &self.fn_ret.clone(), true);
                self.set_dim(e.id, d);
                t
            }
            ExprKind::Block(b) | ExprKind::UnsafeBlock { body: b, .. } => {
                // Desugared statement sequence (A3 multi-`println`, chained
                // comparisons): check like a value block, take its type.
                let (t, _) = self.check_block_expr(b);
                self.set_dim(e.id, self.dim_of(b.id));
                t
            }
            ExprKind::InlineAsm(asm) => {
                if wasm_target() {
                    self.err("E0801", e.span, "inline asm is not available on wasm32-wasi", None);
                }
                if asm.templates.is_empty() {
                    self.err(
                        "E0802",
                        e.span,
                        "`unsafe asm(...)` requires at least one assembly template string",
                        None,
                    );
                }
                for op in &asm.operands {
                    match op {
                        AsmOperand::Reg {
                            dir,
                            expr,
                            place,
                            span,
                            ..
                        } => {
                            if let Some(ex) = expr {
                                let t = self.check_expr(ex);
                                if !ty_has_error(&t)
                                    && !matches!(
                                        t,
                                        Ty::Int32 | Ty::Int64 | Ty::Float64 | Ty::Bool
                                    )
                                {
                                    self.err(
                                        "E0803",
                                        *span,
                                        format!(
                                            "unsupported inline asm operand type `{}` (expected Int32, Int64, Float64, or Bool)",
                                            t.display()
                                        ),
                                        None,
                                    );
                                }
                            }
                            if let Some(pl) = place {
                                if let Some((t, is_mut, _)) = self.check_place(pl) {
                                    if matches!(dir, AsmDir::Out | AsmDir::InOut | AsmDir::LateOut)
                                        && !is_mut
                                    {
                                        self.err(
                                            "E0205",
                                            *span,
                                            "cannot write asm output to `Read<T>` binding",
                                            Some("declare the binding as `Write<T>`".into()),
                                        );
                                    }
                                    if !ty_has_error(&t)
                                        && !matches!(
                                            t,
                                            Ty::Int32 | Ty::Int64 | Ty::Float64 | Ty::Bool
                                        )
                                    {
                                        self.err(
                                            "E0803",
                                            *span,
                                            format!(
                                                "unsupported inline asm output type `{}` (expected Int32, Int64, Float64, or Bool)",
                                                t.display()
                                            ),
                                            None,
                                        );
                                    }
                                }
                            }
                        }
                        AsmOperand::Const { expr, span } => {
                            let t = self.check_expr(expr);
                            if !ty_has_error(&t) && !matches!(t, Ty::Int32 | Ty::Int64) {
                                self.err(
                                    "E0803",
                                    *span,
                                    format!(
                                        "asm `const` operand must be Int32 or Int64, got `{}`",
                                        t.display()
                                    ),
                                    None,
                                );
                            }
                        }
                    }
                }
                Ty::Unit
            }
            ExprKind::InlineForeign(f) => {
                if wasm_target() {
                    self.err("E0801", e.span, "inline foreign code is not available on wasm32-wasi", None);
                }
                let mut seen_names = std::collections::HashSet::new();
                let mut arg_tys = Vec::with_capacity(f.args.len());
                for arg in &f.args {
                    if !seen_names.insert(arg.name.clone()) {
                        self.err(
                            "E0102",
                            arg.name_span,
                            format!("duplicate capture parameter `{}`", arg.name),
                            None,
                        );
                    }
                    let decl_ty = self.resolve_ty(&arg.ty, arg.name_span);
                    if !ty_has_error(&decl_ty) && !is_foreign_abi_param_ty(&decl_ty) {
                        self.err(
                            "E0803",
                            arg.name_span,
                            format!(
                                "unsupported inline foreign parameter type `{}` (supported: Int32, Int64, Float64, Bool, &String)",
                                decl_ty.display()
                            ),
                            None,
                        );
                    }
                    let expr_ty = self.check_expr(&arg.expr);
                    let ok = decl_ty == expr_ty
                        || matches!(
                            (&decl_ty, &expr_ty),
                            (
                                Ty::Reference {
                                    mutable: false,
                                    inner: a,
                                    ..
                                },
                                Ty::Reference { inner: b, .. }
                            ) if a == b
                        );
                    if !ty_has_error(&decl_ty) && !ty_has_error(&expr_ty) && !ok {
                        self.err(
                            "E0202",
                            arg.expr.span,
                            format!(
                                "capture `{}` expects `{}`, found `{}`",
                                arg.name,
                                decl_ty.display(),
                                expr_ty.display()
                            ),
                            None,
                        );
                    }
                    arg_tys.push(decl_ty);
                }
                let ret_ty = self.resolve_ty(&f.ret, f.ret_span);
                if !ty_has_error(&ret_ty) && !is_foreign_abi_ret_ty(&ret_ty) {
                    self.err(
                        "E0803",
                        f.ret_span,
                        format!(
                            "unsupported inline foreign return type `{}` (supported: Int32, Int64, Float64, Bool, ())",
                            ret_ty.display()
                        ),
                        None,
                    );
                }
                self.foreign_sigs.insert(e.id, (arg_tys, ret_ty.clone()));
                ret_ty
            }
            ExprKind::Loop { body } => {
                self.loop_stack.push(LoopCtx {
                    is_expr: true,
                    breaks: vec![],
                    plain_break: false,
                });
                let rt = self.fn_ret.clone();
                let (bt, bflow) = self.check_block(body, &rt);
                let ctx = self.loop_stack.pop().expect("loop stack underflow");
                if matches!(bflow, Flow::Normal) && bt != Ty::Unit && !ty_has_error(&bt) {
                    self.err(
                        "E0201",
                        body.span,
                        "`loop` body must evaluate to `()`",
                        None,
                    );
                }
                // All `break v` values must agree; no `break v` means the loop
                // diverges (runs forever) - type it as Unit here. Mixing plain
                // `break` with `break v` would leave the result uninitialized.
                if ctx.plain_break && !ctx.breaks.is_empty() {
                    self.err(
                        "E0201",
                        e.span,
                        "cannot mix plain `break` with `break` carrying a value in a `loop` value",
                        None,
                    );
                    return self.insert(e.id, Ty::Error);
                }
                let mut it = ctx.breaks.iter();
                match it.next() {
                    None => Ty::Unit,
                    Some(first) => {
                        let mut ty = first.clone();
                        for b in it {
                            if *b != ty {
                                if ty_has_error(&ty) || ty_has_error(b) {
                                    ty = Ty::Error;
                                    break;
                                }
                                self.err(
                                    "E0201",
                                    e.span,
                                    format!(
                                        "`break` values disagree: {} vs {}",
                                        ty.name(),
                                        b.name()
                                    ),
                                    None,
                                );
                                ty = Ty::Error;
                                break;
                            }
                        }
                        ty
                    }
                }
            }
            ExprKind::OptField {
                base,
                field,
                field_span,
                ..
            } => {
                let bt = self.check_expr(base);
                if ty_has_error(&bt) {
                    return self.insert(e.id, Ty::Error);
                }
                let payload = match &bt {
                    Ty::Generic { base, args } if base == "Option" && args.len() == 1 => {
                        args[0].clone()
                    }
                    _ => {
                        self.err(
                            "E0201",
                            *field_span,
                            format!("`?.` needs an `Option<T>` base, found {}", bt.name()),
                            None,
                        );
                        return self.insert(e.id, Ty::Error);
                    }
                };
                match payload {
                Ty::Struct(sn) => match self.structs.get(&sn).cloned() {
                        Some(def) => match def.fields.iter().find(|(f, _)| f == field) {
                            Some((_, fty)) => {
                                let key = Self::inst_key("Option", std::slice::from_ref(fty));
                                self.generic_insts
                                    .insert(key, ("Option".to_string(), vec![fty.clone()]));
                                Ty::Generic {
                                    base: "Option".to_string(),
                                    args: vec![fty.clone()],
                                }
                            }
                            None => {
                                self.err(
                                    "E0401",
                                    *field_span,
                                    format!("unknown field `{}.{}`", sn, field),
                                    None,
                                );
                                Ty::Error
                            }
                        },
                        None => Ty::Unit,
                    },
                    other => {
                        if ty_has_error(&other) {
                            return Ty::Error;
                        }
                        self.err(
                            "E0201",
                            *field_span,
                            format!("`?.` payload {} has no fields", other.name()),
                            None,
                        );
                        Ty::Error
                    }
                }
            }
            ExprKind::Try { expr, .. } => {
                // T-Prop (0.1.0): operand `Result<T, E>` requires enclosing
                // `Result<U, E>` (identical error type; `From` deferred);
                // operand `Option<T>` requires enclosing `Option<U>`.
                // Success type is unconstrained (flows into the body).
                let ot = self.check_expr(expr);
                if ty_has_error(&ot) {
                    return Ty::Error;
                }
                let fret = self.fn_ret.clone();
                match (&ot, &fret) {
                    (
                        Ty::Generic {
                            base: ob,
                            args: oargs,
                        },
                        Ty::Generic { base: fb, args: _ },
                    ) if ob == "Result" && fb == "Result" && oargs.len() == 2 => {
                        // Error-type identity (no From conversions yet).
                        if let Ty::Generic { args: fargs, .. } = &fret {
                            if fargs.len() == 2 && fargs[1] != oargs[1] && !ty_has_error(&fargs[1])
                            {
                                self.err(
                                    "E0702",
                                    e.span,
                                    format!(
                                        "`?` needs identical error types (found {} vs {}); error conversion is deferred",
                                        oargs[1].name(),
                                        fargs[1].name()
                                    ),
                                    None,
                                );
                            }
                        }
                        oargs[0].clone()
                    }
                    (
                        Ty::Generic {
                            base: ob,
                            args: oargs,
                        },
                        Ty::Generic { base: fb, args: _ },
                    ) if ob == "Option" && fb == "Option" && oargs.len() == 1 => oargs[0].clone(),
                    _ => {
                        if ty_has_error(&fret) {
                            return Ty::Error;
                        }
                        self.err(
                            "E0702",
                            e.span,
                            format!(
                                "`?` on {} needs an enclosing function returning `Result`/`Option` (found {})",
                                ot.name(),
                                fret.name()
                            ),
                            Some("return a `Result`/`Option` from this function to use `?`".into()),
                        );
                        Ty::Error
                    }
                }
            }
            ExprKind::VecRepeat { value, len } => {
                let (target_base_opt, bounded_cap, exp_elem): (Option<String>, Option<usize>, Option<Ty>) = match &self.expected {
                    Some(Ty::Generic { base, args }) if base == "Vec" && args.len() == 1 => {
                        (Some("Vec".to_string()), None, Some(args[0].clone()))
                    }
                    Some(Ty::Generic { base, args }) if base == "Array1" && args.len() == 1 => {
                        (Some("Array1".to_string()), None, Some(args[0].clone()))
                    }
                    Some(Ty::Generic { base, args })
                        if bounded_vec_cap(base).is_some() && args.len() == 1 =>
                    {
                        (Some(base.clone()), bounded_vec_cap(base), Some(args[0].clone()))
                    }
                    Some(Ty::Generic { base, args })
                        if bounded_region_vec_info(base).is_some() && args.len() == 1 =>
                    {
                        let cap = bounded_region_vec_info(base).map(|(c, _)| c);
                        (Some(base.clone()), cap, Some(args[0].clone()))
                    }
                    Some(Ty::Generic { base, args })
                        if arena_vec_region(base).is_some() && args.len() == 1 =>
                    {
                        (Some(base.clone()), None, Some(args[0].clone()))
                    }
                    _ => (None, None, None),
                };
                let target_base = target_base_opt.unwrap_or_else(|| "Vec".to_string());
                if bounded_vec_cap(&target_base).is_none() {
                    self.check_alloc_effect(e.span, &format!("constructing `{}` collection", target_base));
                }
                let saved_exp = self.expected.clone();
                if let Some(t) = exp_elem.clone() {
                    self.expected = Some(t);
                }
                let t = self.check_expr(value);
                self.expected = saved_exp;
                if !ty_has_error(&t) && !is_copy_ty(&t, &self.structs, &self.enums, &self.hooked) {
                    self.err(
                        "E0201",
                        value.span,
                        format!(
                            "`[value; n]` requires a copyable element type, found {}",
                            t.name()
                        ),
                        None,
                    );
                }
                if let Some(cap) = bounded_cap {
                    if *len > cap {
                        self.err(
                            "E0201",
                            e.span,
                            format!(
                                "bounded collection capacity {} exceeded: literal has {} elements",
                                cap,
                                len
                            ),
                            None,
                        );
                    }
                }
                let vt = if let Some(exp) = exp_elem {
                    if exp != t && !ty_has_error(&exp) && !ty_has_error(&t) {
                        self.err(
                            "E0201",
                            value.span,
                            format!(
                                "expected {}<{}>, found {}<{}>",
                                target_base,
                                exp.name(),
                                target_base,
                                t.name()
                            ),
                            None,
                        );
                    }
                    Ty::Generic {
                        base: target_base,
                        args: vec![exp],
                    }
                } else {
                    Ty::Generic {
                        base: target_base,
                        args: vec![t],
                    }
                };
                self.record_ty(&vt);
                vt
            }
            ExprKind::VecMacro { elems } => {
                self.tag_effects(Effects { io: false, net: false, alloc: true });
                // Element type and storage representation come from the destination type
                // (Type-Directed Materialization), or default to `Vec<T>` when unannotated.
                let (target_base_opt, bounded_cap, exp_elem): (Option<String>, Option<usize>, Option<Ty>) = match &self.expected {
                    Some(Ty::Generic { base, args }) if base == "Vec" && args.len() == 1 => {
                        (Some("Vec".to_string()), None, Some(args[0].clone()))
                    }
                    Some(Ty::Generic { base, args }) if base == "Array1" && args.len() == 1 => {
                        (Some("Array1".to_string()), None, Some(args[0].clone()))
                    }
                    Some(Ty::Generic { base, args })
                        if bounded_vec_cap(base).is_some() && args.len() == 1 =>
                    {
                        (Some(base.clone()), bounded_vec_cap(base), Some(args[0].clone()))
                    }
                    Some(Ty::Generic { base, args })
                        if bounded_region_vec_info(base).is_some() && args.len() == 1 =>
                    {
                        let cap = bounded_region_vec_info(base).map(|(c, _)| c);
                        (Some(base.clone()), cap, Some(args[0].clone()))
                    }
                    Some(Ty::Generic { base, args })
                        if arena_vec_region(base).is_some() && args.len() == 1 =>
                    {
                        (Some(base.clone()), None, Some(args[0].clone()))
                    }
                    _ => (None, None, None),
                };
                if let Some(cap) = bounded_cap {
                    if elems.len() > cap {
                        self.err(
                            "E0201",
                            e.span,
                            format!(
                                "bounded collection capacity {} exceeded: literal has {} elements",
                                cap,
                                elems.len()
                            ),
                            None,
                        );
                    }
                }
                let target_base = target_base_opt.unwrap_or_else(|| "Vec".to_string());
                if bounded_vec_cap(&target_base).is_none() {
                    self.check_alloc_effect(e.span, &format!("constructing `{}` collection", target_base));
                }
                if elems.is_empty() {
                    match exp_elem {
                        Some(t) => {
                            let vt = Ty::Generic {
                                base: target_base,
                                args: vec![t],
                            };
                            self.record_ty(&vt);
                            vt
                        }
                        None => {
                            self.err(
                                "E0201",
                                e.span,
                                "`vec![]` needs an expected `Vec<T>` or `BoundedVec<T, N>` type; annotate the binding",
                                None,
                            );
                            Ty::Error
                        }
                    }
                } else {
                    // Seed the expected element type from the annotation,
                    // else from the first element, so bare constructors
                    // (`None`, `Missing`) resolve against their siblings:
                    // `vec![Some(1), None]`, `vec![Present(1.0), Missing]`.
                    let mut seed: Option<Ty> = exp_elem.clone();
                    let mut t0_opt: Option<Ty> = None;
                    for (idx, el) in elems.iter().enumerate() {
                        // Qualified variants (`Missing::Missing`) read the
                        // ambient expectation: seed it when known.
                        let saved_exp = self.expected.clone();
                        if exp_elem.is_some() || (idx > 0 && self.expected.is_none()) {
                            self.expected = seed.clone();
                        }
                        let t = match self.ctor_use(el) {
                            Some((cn, cargs)) => {
                                let exp = seed.as_ref().or(t0_opt.as_ref());
                                self.check_ctor_call(el.id, el.span, &cn, &cargs, exp)
                            }
                            None => self.check_expr(el),
                        };
                        self.expected = saved_exp;
                        if seed.is_none() {
                            seed = Some(t.clone());
                        }
                        match &t0_opt {
                            None => t0_opt = Some(t),
                            Some(t0) => {
                                if t != *t0 && !ty_has_error(t0) && !ty_has_error(&t) {
                                    self.err(
                                        "E0201",
                                        el.span,
                                        format!(
                                            "`vec!` elements must share one type (found {} vs {})",
                                            t0.name(),
                                            t.name()
                                        ),
                                        None,
                                    );
                                }
                            }
                        }
                    }
                    let t0 = t0_opt.unwrap_or(Ty::Unit);
                    let vt = if let Some(exp) = exp_elem {
                        if exp != t0 && !ty_has_error(&exp) && !ty_has_error(&t0) {
                            self.err(
                                "E0201",
                                e.span,
                                format!("expected {}<{}>, found {}<{}>", target_base, exp.name(), target_base, t0.name()),
                                None,
                            );
                        }
                        Ty::Generic {
                            base: target_base,
                            args: vec![exp],
                        }
                    } else {
                        Ty::Generic {
                            base: target_base,
                            args: vec![t0],
                        }
                    };
                    self.record_ty(&vt);
                    vt
                }
            }
            ExprKind::Method {
                receiver,
                method,
                method_span,
                args: call_args,
            } => {
                let rt = self.check_expr(receiver);
                match method.as_str() {
                    "read_at" | "write_at" | "close" => self.tag_effects(Effects {
                        io: true,
                        net: false,
                        alloc: false,
                    }),
                    "clone" | "to_string" | "slice" | "push" | "insert"
                    | "extend_from_slice" | "get_or_insert" | "keys" | "values"
                    | "chars" => self.tag_effects(Effects {
                        io: false,
                        net: false,
                        alloc: true,
                    }),
                    _ => {}
                }
                // W1005: every method borrows its receiver (pointer model),
                // so calling one on a `.clone()` temporary is needless;
                // borrow the original instead.
                if !ty_has_error(&rt) {
                    if let ExprKind::Method {
                        method,
                        method_span: inner,
                        ..
                    } = &receiver.kind
                    {
                        if method == "clone" {
                            // Span starts at the `.` so `fix` deletes the
                            // whole call (the rule asserts the `()` tail).
                            self.warn(
                                "W1005",
                                Span::new(inner.start - 1, inner.end),
                                "needless `.clone()`; methods borrow",
                            );
                        }
                    }
                }
                let ref_mut = match &rt {
                    Ty::Reference { mutable, .. } => Some(*mutable),
                    _ => None,
                };
                let rt = match rt {
                    Ty::Reference { inner, .. } => *inner,
                    other => other,
                };
                if ref_mut == Some(false)
                    && matches!(
                        method.as_str(),
                        "push" | "pop" | "clear" | "push_str" | "reserve" | "resize" | "fill" | "copy_from" | "sort"
                    )
                {
                    self.err(
                        "E0205",
                        *method_span,
                        format!("cannot call mutating method `{}` through read-only `Reference`", method),
                        Some("use `MutableReference<T>` (`borrow_mut`) instead".into()),
                    );
                }
                match rt {
                    Ty::Generic { base, args } if base == "Pair" && args.len() == 1 => {
                        let elem = args[0].clone();
                        match method.as_str() {
                            "first" | "second" => { if !call_args.is_empty() { self.err("E0201", *method_span, format!("`{}` takes no arguments", method), None); } elem }
                            _ => { self.err("E0401", *method_span, format!("unknown method `{}` (available on Pair: first, second)", method), None); Ty::Error }
                        }
                    }
                    Ty::Generic { base, args } if args.is_empty() && (base == "F64x4" || base == "I32x8") => {
                        let t = self.check_simd_method(&base, e.span, method, *method_span, call_args);
                        t
                    }
                    Ty::Generic { base, args } if base == "Bytes" && args.is_empty() => {
                        let t = self.check_bytes_method(e.span, method, *method_span, call_args);
                        self.record_ty(&t);
                        t
                    }
                    Ty::Generic { base, args } if base == "BytesView" && args.is_empty() => {
                        let t = self.check_bytesview_method(e.span, method, *method_span, call_args);
                        self.record_ty(&t);
                        t
                    }
                    Ty::Generic { base, args } if base == "FileHandle" && args.is_empty() => {
                        let t = self.check_file_handle_method(e.span, method, *method_span, call_args);
                        self.record_ty(&t);
                        t
                    }
                    Ty::Generic { base, args } if base == "MappedFile" && args.is_empty() => {
                        let t = self.check_mapped_file_method(e.span, method, *method_span, call_args);
                        self.record_ty(&t);
                        t
                    }
                    Ty::Generic { base, args } if base == "Arena" && args.len() == 1 => {
                        let elem = args[0].clone();
                        let t = self.check_arena_method(
                            e.span,
                            &elem,
                            method,
                            *method_span,
                            call_args,
                        );
                        self.record_ty(&t);
                        t
                    }
                    Ty::Generic { base, args } if base == "Idx" && args.len() == 1 => {
                        let elem = args[0].clone();
                        let t =
                            self.check_idx_method(e.span, &elem, method, *method_span, call_args);
                        t
                    }
                    Ty::Generic { base, args } if base == "Vec" && args.len() == 1 => {
                        let elem = args[0].clone();
                        if !matches!(method.as_str(), "len" | "capacity" | "is_empty" | "clear" | "pop") {
                            if method != "get" || !is_copy_ty(&elem, &self.structs, &self.enums, &self.hooked) {
                                self.check_alloc_effect(*method_span, &format!("`Vec.{}` allocation", method));
                            }
                        }
                        let t =
                            self.check_vec_method(e.span, &elem, method, *method_span, call_args);
                        self.record_ty(&t);
                        t
                    }
                    Ty::Generic { base, args }
                        if bounded_region_vec_info(&base).is_some() && args.len() == 1 =>
                    {
                        let (cap, _) = bounded_region_vec_info(&base).unwrap();
                        let elem = args[0].clone();
                        if method == "get" && !is_copy_ty(&elem, &self.structs, &self.enums, &self.hooked) {
                            self.check_alloc_effect(*method_span, "cloning non-Copy element in `get`");
                        }
                        let t = self.check_bounded_vec_method(
                            e.span,
                            cap,
                            &elem,
                            method,
                            *method_span,
                            call_args,
                        );
                        self.record_ty(&t);
                        t
                    }
                    Ty::Generic { base, args }
                        if arena_vec_region(&base).is_some() && args.len() == 1 =>
                    {
                        let elem = args[0].clone();
                        if !matches!(method.as_str(), "len" | "capacity" | "is_empty" | "clear" | "pop") {
                            if method != "get" || !is_copy_ty(&elem, &self.structs, &self.enums, &self.hooked) {
                                self.check_alloc_effect(*method_span, &format!("arena vector `.{}` allocation", method));
                            }
                        }
                        let t =
                            self.check_vec_method(e.span, &elem, method, *method_span, call_args);
                        self.record_ty(&t);
                        t
                    }
                    Ty::Generic { base, args }
                        if bounded_vec_cap(&base).is_some() && args.len() == 1 =>
                    {
                        let cap = bounded_vec_cap(&base).unwrap();
                        let elem = args[0].clone();
                        let t = self.check_bounded_vec_method(
                            e.span,
                            cap,
                            &elem,
                            method,
                            *method_span,
                            call_args,
                        );
                        self.record_ty(&t);
                        t
                    }
                    Ty::Generic { base, args }
                        if bounded_str_cap(&base).is_some() && args.is_empty() =>
                    {
                        let cap = bounded_str_cap(&base).unwrap();
                        let t = self.check_bounded_str_method(
                            e.span,
                            cap,
                            method,
                            *method_span,
                            call_args,
                        );
                        self.record_ty(&t);
                        t
                    }
                    Ty::Generic { base, args } if base == "Mat" && args.is_empty() => {
                        let t = self.check_mat_method(e.span, method, *method_span, call_args);
                        self.record_ty(&t);
                        t
                    }
                    Ty::Generic { base, args }
                        if args.len() == 1 && (base == "ArrayD" || array_rank(&base).is_some()) =>
                    {
                        let elem = args[0].clone();
                        let t = self.check_arrayd_method(
                            e.span,
                            &base,
                            &elem,
                            method,
                            *method_span,
                            call_args,
                        );
                        self.record_ty(&t);
                        t
                    }
                    Ty::Generic { base, args } if base == "Factor" && args.is_empty() => {
                        let t = self.check_factor_method(e.span, method, *method_span, call_args);
                        self.record_ty(&t);
                        t
                    }
                    Ty::Generic { base, args } if base == "StringIndex" && args.is_empty() => {
                        let t = self.check_string_index_method(method, *method_span, call_args);
                        self.record_ty(&t);
                        t
                    }
                    Ty::Generic { base, args } if base == "Map" && args.len() == 2 => {
                        let k = args[0].clone();
                        let v = args[1].clone();
                        let t = self.check_map_method(&k, &v, method, *method_span, call_args);
                        self.record_ty(&t);
                        t
                    }
                Ty::Str => {
                        let t = self.check_str_method(e.span, method, *method_span, call_args);
                        self.record_ty(&t);
                        t
                    }
                    Ty::Generic { base, args } if base == "Rng" && args.is_empty() => {
                        self.check_rng_method(e.span, method, *method_span, call_args)
                    }
                    _ => {
                        if ty_has_error(&rt) {
                            return Ty::Error;
                        }
                        // UFCS (C2): `x.f(args)` falls back to free
                        // `f(x, args)` when the receiver type has no methods.
                        // Real methods always win (earlier arms).
                        let ufcs = self
                            .resolve_fun(method, call_args.len() + 1)
                            .and_then(|fid| self.sigs.get(&fid).cloned())
                            .filter(|(pt, _)| pt.first().is_some_and(|p| p == &rt));
                        match ufcs {
                            Some(_) => {
                                let mut uargs: Vec<Expr> = Vec::with_capacity(call_args.len() + 1);
                                uargs.push((**receiver).clone());
                                uargs.extend(call_args.iter().cloned());
                                let t = self.check_call(e.id, e.span, method, &uargs);
                                self.record_ty(&t);
                                t
                            }
                            None => {
                                self.err(
                                    "E0401",
                                    *method_span,
                                    format!(
                                        "type {} has no methods",
                                        rt.name()
                                    ),
                                    None,
                                );
                                Ty::Error
                            }
                        }
                    }
                }
            }
            ExprKind::Cast {
                expr,
                target,
                from_suffix,
                ..
            } => {
                let st = self.check_expr(expr);
                if ty_has_error(&st) {
                    return Ty::Error;
                }
                if !can_cast(&st, target) {
                    self.err(
                        "E0201",
                        e.span,
                        format!("cannot cast {} to {}", st.name(), target.name()),
                        Some("supported: int<->int, int<->Float64 (float->int saturates)".into()),
                    );
                }
                if st == *target && !*from_suffix {
                    // Span covers exactly the ` as T` suffix so `fix`
                    // deletes it verbatim (render points at the needless part).
                    // Suffix sugar never reaches here: `1i64` reports W1006.
                    self.warn(
                        "W1003",
                        Span::new(expr.span.end, e.span.end),
                        format!("needless `as` (already {})", st.name()),
                    );
                }
                // Casts change representation, never dimension.
                let d = self.dim_of(expr.id);
                self.set_dim(e.id, d);
                target.clone()
            }
            ExprKind::AsUnit { expr, unit } => {
                // `x as @unit`: numeric only; dimensionless operands adopt
                // the dimension, same-vector operands convert scales,
                // anything else is E0201. No runtime effect beyond scale.
                let t = self.check_expr(expr);
                if ty_has_error(&t) {
                    return self.insert(e.id, Ty::Error);
                }
                match t {
                    Ty::Int32 | Ty::Int64 | Ty::Float64 => {}
                    _ => {
                        self.err(
                            "E0201",
                            e.span,
                            format!("`as @unit` needs a number, found {}", t.name()),
                            None,
                        );
                        return self.insert(e.id, Ty::Error);
                    }
                }
                let want = self.eval_unit_expr(unit);
                self.note_non_si(&want, unit);
                let have = self.dim_of(expr.id);
                if !have.is_dimensionless() && !want.same_dim(&have) {
                    self.err(
                        "E0201",
                        e.span,
                        format!("cannot interpret {} as {}", have.display(), want.display()),
                        Some("dimensions must agree; convert explicitly".into()),
                    );
                }
                self.set_dim(e.id, want);
                t
            }
            ExprKind::StructLit { name, fields, .. } => {
                let qname = self.resolve_type(name);
                let def = match qname.as_ref().and_then(|q| self.structs.get(q)).cloned() {
                    Some(d) => d,
                    None => {
                        if self
                            .resolve_type(name)
                            .as_ref()
                            .is_some_and(|q| self.enums.contains_key(q))
                        {
                            self.err(
                                "E0201",
                                e.span,
                                format!("`{}` is an enum; use `{}::Variant(..)`", name, name),
                                None,
                            );
                        } else if self.fun_name_exists(name) {
                            self.err(
                                "E0201",
                                e.span,
                                format!("`{}` is a function, not a struct", name),
                                None,
                            );
                        } else {
                            self.err("E0401", e.span, format!("unknown type `{}`", name), None);
                        }
                        return self.insert(e.id, Ty::Error);
                    }
                };
                if def.is_tuple {
                    self.err(
                        "E0201",
                        e.span,
                        format!(
                            "`{}` is a tuple struct; construct it with `{}(..)`",
                            name, name
                        ),
                        None,
                    );
                    return self.insert(
                        e.id,
                Ty::Struct(qname.clone().unwrap_or_else(|| name.clone())),
                    );
                }
                if fields.is_empty() && def.fields.is_empty() {
                    // Unit struct `Empty {}`.
                    return self.insert(
                        e.id,
                Ty::Struct(qname.clone().unwrap_or_else(|| name.clone())),
                    );
                }
                // Duplicate + unknown + missing checks.
                let mut seen = std::collections::HashSet::new();
                for (fname, fspan, _) in fields {
                    if !seen.insert(fname.clone()) {
                        self.err(
                            "E0401",
                            *fspan,
                            format!("duplicate field `{}`", fname),
                            None,
                        );
                    }
                    if !def.fields.iter().any(|(f, _)| f == fname) {
                        let avail: Vec<&str> = def.fields.iter().map(|(f, _)| f.as_str()).collect();
                        self.err(
                            "E0401",
                            *fspan,
                            format!(
                                "unknown field `{}.{}` (available: {})",
                                name,
                                fname,
                                avail.join(", ")
                            ),
                            None,
                        );
                    }
                }
                for (fname, fty) in &def.fields {
                    match fields.iter().find(|(f, _, _)| f == fname) {
                        None => {
                            self.err(
                                "E0201",
                                e.span,
                                format!("missing field `{}.{}`", name, fname),
                                None,
                            );
                        }
                        Some((_, _, fexpr)) => {
                            let saved = self.expected.clone();
                            self.expected = Some(fty.clone());
                            let at = match self.ctor_use(fexpr) {
                                Some((cn, cargs)) => {
                                    self.check_ctor_call(fexpr.id, fexpr.span, &cn, &cargs, Some(fty))
                                }
                                None => self.check_expr(fexpr),
                            };
                            self.expected = saved;
                            if at != *fty && !ty_has_error(&at) && !ty_has_error(fty) {
                                self.err(
                                    "E0201",
                                    fexpr.span,
                                    format!(
                                        "field `{}` is {}, but value is {}",
                                        fname,
                                        fty.name(),
                                        at.name()
                                    ),
                                    None,
                                );
                            }
                        }
                    }
                }
                self.insert(e.id, Ty::Struct(qname.unwrap_or_else(|| name.clone())))
            }
            ExprKind::Field {
                base,
                field,
                field_span,
                ..
            } => {
                let bt = self.check_expr(base);
                match bt {
                Ty::Struct(sn) => match self.structs.get(&sn).cloned() {
                        Some(def) => match def.fields.iter().find(|(f, _)| f == field) {
                            Some((_, fty)) => fty.clone(),
                            None => {
                                let avail: Vec<&str> =
                                    def.fields.iter().map(|(f, _)| f.as_str()).collect();
                                self.err(
                                    "E0401",
                                    *field_span,
                                    format!(
                                        "unknown field `{}.{}` (available: {})",
                                        sn,
                                        field,
                                        avail.join(", ")
                                    ),
                                    None,
                                );
                                Ty::Error
                            }
                        },
                        None => Ty::Unit,
                    },
                    Ty::Enum(en) => {
                        self.err(
                            "E0201",
                            *field_span,
                            format!("enum `{}` has no fields; match on its variants instead", en),
                            None,
                        );
                        Ty::Error
                    }
                    Ty::Pointer { inner } if field == "value" => *inner.clone(),
                    Ty::Reference { inner, .. } => {
                        // Primary `.value` deref when inner is not a struct with a `value` field.
                        if field == "value" {
                            let has_value_field = match inner.as_ref() {
                Ty::Struct(sn) => self
                                    .structs
                                    .get(sn)
                                    .map(|d| d.fields.iter().any(|(f, _)| f == "value"))
                                    .unwrap_or(false),
                                _ => false,
                            };
                            if !has_value_field {
                                return self.insert(e.id, *inner.clone());
                            }
                        }
                        // Auto-deref for field access through references.
                        match inner.as_ref() {
                Ty::Struct(sn) => match self.structs.get(sn).cloned() {
                                Some(def) => match def.fields.iter().find(|(f, _)| f == field) {
                                    Some((_, fty)) => fty.clone(),
                                    None => {
                                        self.err(
                                            "E0401",
                                            *field_span,
                                            format!("unknown field `{}.{}`", sn, field),
                                            None,
                                        );
                                        Ty::Error
                                    }
                                },
                                None => Ty::Unit,
                            },
                            _ => {
                                self.err(
                                    "E0201",
                                    *field_span,
                                    "cannot access fields through this reference",
                                    None,
                                );
                                Ty::Error
                            }
                        }
                    }
                    other => {
                        if ty_has_error(&other) {
                            return Ty::Error;
                        }
                        self.err(
                            "E0201",
                            *field_span,
                            format!("type {} has no fields", other.name()),
                            None,
                        );
                        Ty::Error
                    }
                }
            }
            ExprKind::Index { base, indices } => {
                let bt = self.check_expr(base);
                match self.check_index_operands(e.span, &bt, indices) {
                    Some(t) => {
                        self.record_ty(&t);
                        t
                    }
                    None => Ty::Error,
                }
            }
            ExprKind::AddrOf { expr, mutable, .. } => {
                // Borrows need variable-rooted places (no temporaries: they
                // would dangle). Fresh elided lifetime per borrow.
                match Self::borrow_root(expr) {
                    None if self.borrow_temp_ok => {
                        // Call-argument temporary: materializes to a
                        // statement temp in codegen; the borrow cannot
                        // escape because the call result is not a
                        // reference (gated at the call site).
                        let inner = self.check_expr(expr);
                        if !*mutable && matches!(self.expected, Some(Ty::Pointer { .. })) {
                            Ty::Pointer {
                                inner: Box::new(inner),
                            }
                        } else {
                            Ty::Reference {
                                lifetime: None,
                                mutable: *mutable,
                                inner: Box::new(inner),
                            }
                        }
                    }
                    None => {
                        self.err(
                            "E0303",
                            e.span,
                            "cannot borrow a temporary value (it would dangle)",
                            Some("bind it with `var` first".into()),
                        );
                        Ty::Error
                    }
                    Some(root) => {
                        if *mutable {
                            // `&mut` needs a mutable (`var`) root path.
                            let ok = match self.lookup(&root).cloned() {
                                Some(l) => l.mutable,
                                None => self
                                    .globals
                                    .get(&root)
                                    .map(|g| g.mutable)
                                    .unwrap_or(false),
                            };
                            if !ok {
                                let tn = self
                                    .lookup(&root)
                                    .map(|l| l.ty.name())
                                    .or_else(|| self.globals.get(&root).map(|g| g.ty.name()))
                                    .unwrap_or_else(|| "T".to_string());
                                self.err(
                                    "E0205",
                                    e.span,
                                    format!("cannot mutably borrow `Read<T>` binding `{}`", root),
                                    Some(format!(
                                        "declare `{}` as `Write<{}>`, e.g. `var {}: Write<{}> = ...`",
                                        root, tn, root, tn
                                    )),
                                );
                                return self.insert(e.id, Ty::Error);
                            }
                        }
                        let inner = self.check_expr(expr);
                        if !*mutable && matches!(self.expected, Some(Ty::Pointer { .. })) {
                            Ty::Pointer {
                                inner: Box::new(inner),
                            }
                        } else {
                            Ty::Reference {
                                lifetime: None,
                                mutable: *mutable,
                                inner: Box::new(inner),
                            }
                        }
                    }
                }
            }
            ExprKind::RawAddrOf { expr } => {
                match Self::borrow_root(expr) {
                    None => {
                        self.err(
                            "E0303",
                            e.span,
                            "cannot take address of a temporary value",
                            Some("bind it with `var` first".into()),
                        );
                        Ty::Error
                    }
                    Some(_) => {
                        let inner = self.check_expr(expr);
                        Ty::Pointer {
                            inner: Box::new(inner),
                        }
                    }
                }
            }
            ExprKind::Variant {
                ty,
                variant,
                var_span,
                args,
                ..
            } => {
                // Builtin `Option::`/`Result::`/`Missing::` construction. Known sides come
                // from the arguments; unknown sides (`None`, bare `Ok`/`Err`,
                // `Missing::Missing`) come from the expected type; otherwise
                // E0201 (never guess).
                if ty == "Option" || ty == "Result" || ty == "Missing" {
                    let exp = self.expected.clone();
                    let t = self.check_builtin_variant(
                        e.span,
                        ty,
                        variant,
                        *var_span,
                        args,
                        exp.as_ref(),
                    );
                    return self.insert(e.id, t);
                }
                let qtype = self.resolve_type(ty);
                let def = match qtype.as_ref().and_then(|q| self.enums.get(q)).cloned() {
                    Some(d) => d,
                    None => {
                        if qtype.as_ref().is_some_and(|q| self.structs.contains_key(q)) {
                            self.err(
                                "E0201",
                                e.span,
                                format!("`{}` is a struct; use `{} {{ ... }}`", ty, ty),
                                None,
                            );
                        } else {
                            self.err("E0401", e.span, format!("unknown type `{}`", ty), None);
                        }
                        return self.insert(e.id, Ty::Error);
                    }
                };
                match def.variants.iter().find(|(v, _)| v == variant) {
                    None => {
                        let avail: Vec<&str> =
                            def.variants.iter().map(|(v, _)| v.as_str()).collect();
                        self.err(
                            "E0401",
                            *var_span,
                            format!(
                                "unknown variant `{}::{}` (available: {})",
                                ty,
                                variant,
                                avail.join(", ")
                            ),
                            None,
                        );
                        self.insert(e.id, Ty::Enum(qtype.unwrap_or_else(|| ty.clone())))
                    }
                    Some((_, payload)) => {
                        let what = format!("{}::{}", ty, variant);
                        let fields: Vec<(String, Ty)> = payload
                            .iter()
                            .enumerate()
                            .map(|(i, t)| (format!("_{}", i), t.clone()))
                            .collect();
                        let ret = Ty::Enum(qtype.unwrap_or_else(|| ty.clone()));
                        self.check_tuple_ctor(e.span, &what, &fields, args, ret)
                    }
                }
            }
        };
        self.insert(e.id, ty)
    }

    fn check_block_expr(&mut self, b: &Block) -> (Ty, bool) {
        // Uniform blocks: value-position blocks check statements with
        // the enclosing function's real return type, so `return`
        // inside if/match arms diverges the arm instead of erroring
        // E0800. Unlike `check_block`, the outer expected type stays
        // visible during statements: desugars such as comprehensions
        // rely on it reaching an accumulator `vec![]` init.
        self.locals.push(HashMap::new());
        let saved_exp = self.expected.clone();
        let ret_ty = self.fn_ret.clone();
        let mut diverged = false;
        for stmt in &b.stmts {
            let flow = self.check_stmt(stmt, &ret_ty);
            if matches!(flow, Flow::Return | Flow::Break | Flow::Continue)
                || stmt_tree_has_return(stmt)
            {
                diverged = true;
            }
        }
        self.expected = saved_exp.clone();
        let t = match &b.tail {
            Some(e) => self.check_expr(e),
            None => Ty::Unit,
        };
        self.expected = saved_exp;
        self.types.insert(b.id, t.clone());
        let bd = match &b.tail {
            Some(e) => self.dim_of(e.id),
            None => Dim::dimensionless(),
        };
        self.set_dim(b.id, bd);
        self.locals.pop();
        (t, diverged && b.tail.is_none())
    }

    /// Whether `name` is shadowed by a user binding (locals only; a `fun`
    /// with a ctor name is itself an error magnet we leave alone).
    fn shadowed(&self, name: &str) -> bool {
        self.locals.iter().rev().any(|m| m.contains_key(name))
    }

    /// Whether an expression is an Option/Result/Missing constructor call
    /// that needs an expected type (`None`/`Missing` bare, or
    /// `Some`/`Ok`/`Err`/`Present` calls). User bindings/functions with
    /// those names shadow the builtins.
    fn ctor_use(&self, e: &Expr) -> Option<(String, Vec<Expr>)> {
        match &e.kind {
            ExprKind::Var(n) if n == "None" && !self.shadowed(n) => {
                Some(("None".to_string(), vec![]))
            }
            ExprKind::Var(n) if n == "Missing" && !self.shadowed(n) => {
                Some(("Missing".to_string(), vec![]))
            }
            ExprKind::Call { name, args }
                if name == "None" && args.is_empty() && !self.shadowed(name) =>
            {
                Some(("None".to_string(), vec![]))
            }
            ExprKind::Call { name, args }
                if name == "Missing" && args.is_empty() && !self.shadowed(name) =>
            {
                Some(("Missing".to_string(), vec![]))
            }
            ExprKind::Call { name, args }
                if (name == "Some" || name == "Ok" || name == "Err" || name == "Present")
                    && !self.fun_name_exists(name) =>
            {
                Some((name.clone(), args.clone()))
            }
            _ => None,
        }
    }

    /// Check `None` / `Some(v)` / `Ok(v)` / `Err(e)` against an optional
    /// expected `Option<T>` / `Result<T, E>` type. Without enough information
    /// (bare `None`, `Ok`/`Err` without annotation) this is E0201 rather than
    /// a guess. Returns the constructed type.
    fn check_ctor_call(
        &mut self,
        id: crate::ast::NodeId,
        span: Span,
        name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
    ) -> Ty {
        let ret = self.check_ctor_call_inner(span, name, args, expected);
        self.types.insert(id, ret.clone());
        ret
    }

    fn check_ctor_call_inner(
        &mut self,
        span: Span,
        name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
    ) -> Ty {
        // Validate arity first.
        let arity_ok = match name {
            "None" | "Missing" => {
                if !args.is_empty() {
                    self.err(
                        "E0201",
                        span,
                        format!("`{}` takes no arguments", name),
                        None,
                    );
                    false
                } else {
                    true
                }
            }
            "Some" | "Ok" | "Err" | "Present" => {
                if args.len() != 1 {
                    self.err(
                        "E0201",
                        span,
                        format!("`{}` takes exactly 1 argument", name),
                        None,
                    );
                    false
                } else {
                    true
                }
            }
            _ => false,
        };
        if !arity_ok {
            return Ty::Error;
        }
        match name {
            "None" => match expected {
                Some(Ty::Generic { base, args }) if base == "Option" && args.len() == 1 => {
                    Ty::Generic {
                        base: base.clone(),
                        args: args.clone(),
                    }
                }
                Some(other) => {
                    if ty_has_error(other) {
                        return Ty::Error;
                    }
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "`None` needs an `Option<T>` context, found {}",
                            other.name()
                        ),
                        None,
                    );
                    Ty::Error
                }
                None => {
                    self.err(
                        "E0201",
                        span,
                        "`None` needs an expected `Option<T>` type; annotate the binding",
                        Some("e.g. `val x: Option<Int32> = None`".into()),
                    );
                    Ty::Error
                }
            },
            "Missing" => match expected {
                Some(Ty::Generic { base, args }) if base == "Missing" && args.len() == 1 => {
                    Ty::Generic {
                        base: base.clone(),
                        args: args.clone(),
                    }
                }
                Some(other) => {
                    if ty_has_error(other) {
                        return Ty::Error;
                    }
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "`Missing` needs a `Missing<T>` context, found {}",
                            other.name()
                        ),
                        None,
                    );
                    Ty::Error
                }
                None => {
                    self.err(
                        "E0201",
                        span,
                        "`Missing` needs an expected `Missing<T>` type; annotate the binding",
                        Some("e.g. `val x: Missing<Float64> = Missing`".into()),
                    );
                    Ty::Error
                }
            },
            "Some" | "Present" => {
                let want = if name == "Some" { "Option" } else { "Missing" };
                let payload_exp: Option<Ty> = match expected {
                    Some(Ty::Generic { base, args: exp }) if base == want && exp.len() == 1 => {
                        Some(exp[0].clone())
                    }
                    _ => None,
                };
                let saved_exp = self.expected.clone();
                if payload_exp.is_some() {
                    self.expected = payload_exp.clone();
                }
                let at = self.check_expr(&args[0]);
                self.expected = saved_exp;
                match expected {
                    Some(Ty::Generic { base, args: exp }) if base == want && exp.len() == 1 => {
                        if exp[0] != at && !ty_has_error(&exp[0]) && !ty_has_error(&at) {
                            self.err(
                                "E0201",
                                args[0].span,
                                format!("expected {}, found {}", exp[0].name(), at.name()),
                                None,
                            );
                        }
                        Ty::Generic {
                            base: base.clone(),
                            args: exp.clone(),
                        }
                    }
                    Some(other) => {
                        if ty_has_error(other) {
                            return Ty::Error;
                        }
                        self.err(
                            "E0201",
                            span,
                            format!(
                                "`{}(..)` needs a `{}<T>` context, found {}",
                                name,
                                want,
                                other.name()
                            ),
                            None,
                        );
                        Ty::Error
                    }
                    None => {
                        // Record the instantiation for the inferred payload.
                        let key = Self::inst_key(want, std::slice::from_ref(&at));
                        self.generic_insts
                            .insert(key, (want.to_string(), vec![at.clone()]));
                        Ty::Generic {
                            base: want.to_string(),
                            args: vec![at],
                        }
                    }
                }
            }
            "Ok" | "Err" => {
                let is_ok = name == "Ok";
                let payload_exp: Option<Ty> = match expected {
                    Some(Ty::Generic { base, args: exp }) if base == "Result" && exp.len() == 2 => {
                        Some(exp[if is_ok { 0 } else { 1 }].clone())
                    }
                    _ => None,
                };
                let saved_exp = self.expected.clone();
                if payload_exp.is_some() {
                    self.expected = payload_exp.clone();
                }
                let at = self.check_expr(&args[0]);
                self.expected = saved_exp;
                match expected {
                    Some(Ty::Generic { base, args: exp }) if base == "Result" && exp.len() == 2 => {
                        let slot = if is_ok { &exp[0] } else { &exp[1] };
                        if *slot != at && !ty_has_error(slot) && !ty_has_error(&at) {
                            self.err(
                                "E0201",
                                args[0].span,
                                format!("expected {}, found {}", slot.name(), at.name()),
                                None,
                            );
                        }
                        Ty::Generic {
                            base: base.clone(),
                            args: exp.clone(),
                        }
                    }
                    Some(other) => {
                        if ty_has_error(other) {
                            return Ty::Error;
                        }
                        self.err(
                            "E0201",
                            span,
                            format!(
                                "`{}` needs a `Result<T, E>` context, found {}",
                                name,
                                other.name()
                            ),
                            None,
                        );
                        Ty::Error
                    }
                    None => {
                        self.err(
                            "E0201",
                            span,
                            format!(
                                "`{}` needs an expected `Result<T, E>` type; annotate the binding",
                                name
                            ),
                            Some("e.g. `val x: Result<Int32, String> = Ok(1)`".into()),
                        );
                        Ty::Error
                    }
                }
            }
            _ => Ty::Unit,
        }
    }

    /// Check a builtin `Option::`/`Result::` construction. `expected` is
    /// the ambient annotated type, if any.
    fn check_builtin_variant(
        &mut self,
        span: Span,
        ty: &str,
        variant: &str,
        var_span: Span,
        args: &[Expr],
        expected: Option<&Ty>,
    ) -> Ty {
        let shape: Option<(usize, bool)> = match (ty, variant) {
            ("Option", "Some") => Some((1, false)),
            ("Option", "None") => Some((0, false)),
            ("Result", "Ok") => Some((1, false)),
            ("Result", "Err") => Some((1, false)),
            ("Missing", "Present") => Some((1, false)),
            ("Missing", "Missing") => Some((0, false)),
            _ => None,
        };
        let (arity, _) = match shape {
            Some(s) => s,
            None => {
                self.err(
                    "E0401",
                    var_span,
                    format!("unknown variant `{}::{}`", ty, variant),
                    None,
                );
                return Ty::Error;
            }
        };
        if args.len() != arity {
            self.err(
                "E0201",
                span,
                format!("`{}::{}` takes exactly {} argument(s)", ty, variant, arity),
                None,
            );
            return Ty::Error;
        }
        // Expected instantiation, when it names the same builtin.
        let exp_args: Option<Vec<Ty>> = match expected {
            Some(Ty::Generic { base, args }) if base == ty => Some(args.clone()),
            _ => None,
        };
        let mut targs: Vec<Ty> = vec![];
        if arity == 1 {
            let slot0 = match (ty, variant) {
                ("Option", "Some") | ("Missing", "Present") | ("Result", "Ok") => 0,
                ("Result", "Err") => 1,
                _ => 0,
            };
            let payload_exp: Option<Ty> = exp_args
                .as_ref()
                .and_then(|exp| exp.get(slot0).cloned());
            let saved_exp = self.expected.clone();
            if payload_exp.is_some() {
                self.expected = payload_exp.clone();
            }
            let at = self.check_expr(&args[0]);
            self.expected = saved_exp;
            // Positional slot this payload fills: Some/Present->0, Ok->0, Err->1.
            let slot = match (ty, variant) {
                ("Option", "Some") => 0,
                ("Missing", "Present") => 0,
                ("Result", "Ok") => 0,
                ("Result", "Err") => 1,
                _ => 0,
            };
            let width = if ty == "Result" { 2 } else { 1 };
            targs = vec![Ty::Unit; width];
            // If the expected type knows this slot, validate against it.
            if let Some(exp) = exp_args {
                if exp.len() == width
                    && exp[slot] != at
                    && !ty_has_error(&exp[slot])
                    && !ty_has_error(&at)
                {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("expected {}, found {}", exp[slot].name(), at.name()),
                        None,
                    );
                }
                targs = exp;
            } else {
                targs[slot] = at;
                // No expected type: the other side (if any) is unknowable.
                if width == 2 {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "`{}::{}` needs an expected `Result<T, E>` type; annotate the binding",
                            ty, variant
                        ),
                        Some("e.g. `val x: Result<Int32, String> = Ok(1)`".into()),
                    );
                    return Ty::Error;
                }
                if ty == "Option" && variant == "None" || ty == "Missing" && variant == "Missing" {
                    unreachable!("arity-0 handled below");
                }
            }
        } else {
            // Arity 0 (`None`, `Missing::Missing`): payload unknowable
            // without context.
            match exp_args {
                Some(exp) => targs = exp,
                None => {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "`{}::{}` needs an expected type; annotate the binding",
                            ty, variant
                        ),
                        None,
                    );
                    return Ty::Error;
                }
            }
        }
        let key = Self::inst_key(ty, &targs);
        self.generic_insts
            .insert(key, (ty.to_string(), targs.clone()));
        Ty::Generic {
            base: ty.to_string(),
            args: targs,
        }
    }

    /// Check tuple-struct/enum-variant positional construction against
    /// expected field types. Returns the constructed nominal type.
    fn check_tuple_ctor(
        &mut self,
        span: Span,
        what: &str,
        fields: &[(String, Ty)],
        args: &[Expr],
        ret: Ty,
    ) -> Ty {
        if args.len() != fields.len() {
            self.err(
                "E0201",
                span,
                format!(
                    "`{}` takes {} arguments, found {}",
                    what,
                    fields.len(),
                    args.len()
                ),
                None,
            );
        }
        for (a, (_, ft)) in args.iter().zip(fields.iter()) {
            let at = self.check_expr(a);
            if at != *ft && !ty_has_error(&at) && !ty_has_error(ft) {
                self.err(
                    "E0201",
                    a.span,
                    format!("argument is {}, but field expects {}", at.name(), ft.name()),
                    None,
                );
            }
        }
        ret
    }

    // ---------- match checking (Phase C) ----------

    /// Declare every binding in a pattern as poison when the scrutinee
    /// already errored, so arm bodies stay silent (no `unknown variable`
    /// cascades). Dimensions default; only reached on poisoned input.
    fn declare_error_binds(&mut self, pat: &Pat) {
        match pat {
            Pat::Bind(name, _) => {
                if let Some(m) = self.locals.last_mut() {
                    m.insert(
                        name.clone(),
                        Local {
                            ty: Ty::Error,
                            mutable: false,
                            dim: Dim::dimensionless(),
                            is_param: false,
                                                inferred_perm: false,
                        },
                    );
                }
            }
            Pat::Variant { sub, .. } => {
                for s in sub {
                    self.declare_error_binds(s);
                }
            }
            Pat::Struct { fields, .. } => {
                for (fname, sub) in fields {
                    match sub {
                        Some(p) => self.declare_error_binds(p),
                        // `x` shorthand binds the field name itself.
                        None => {
                            self.declare_error_binds(&Pat::Bind(fname.clone(), Span::new(0, 0)))
                        }
                    }
                }
            }
            Pat::Or(alts) => {
                for a in alts {
                    self.declare_error_binds(a);
                }
            }
            _ => {}
        }
    }

    /// Check a pattern against the scrutinee type. Declares bindings in the
    /// current (arm) scope. Returns Err(()) on any error (already reported).
    fn check_pat(
        &mut self,
        pat: &Pat,
        scrut_ty: &Ty,
        scrut_dim: &Dim,
        e_span: Span,
    ) -> Result<(), ()> {
        match pat {
            Pat::Wild => Ok(()),
            Pat::LitInt(v) => {
                let want = if *v > i32::MAX as i64 || *v < i32::MIN as i64 {
                    Ty::Int64
                } else {
                    Ty::Int32
                };
                if *scrut_ty != want && !ty_has_error(scrut_ty) {
                    self.err(
                        "E0201",
                        e_span,
                        format!(
                            "pattern `{}` has type {}, but scrutinee is {}",
                            v,
                            want.name(),
                            scrut_ty.name()
                        ),
                        Some("patterns must match the scrutinee type exactly".into()),
                    );
                    return Err(());
                }
                Ok(())
            }
            Pat::LitFloat(_) => {
                if *scrut_ty != Ty::Float64 && !ty_has_error(scrut_ty) {
                    self.err(
                        "E0201",
                        e_span,
                        format!(
                            "float pattern needs a Float64 scrutinee, found {}",
                            scrut_ty.name()
                        ),
                        None,
                    );
                    return Err(());
                }
                Ok(())
            }
            Pat::LitBool(_) => {
                if *scrut_ty != Ty::Bool && !ty_has_error(scrut_ty) {
                    self.err(
                        "E0201",
                        e_span,
                        format!(
                            "boolean pattern needs a Bool scrutinee, found {}",
                            scrut_ty.name()
                        ),
                        None,
                    );
                    return Err(());
                }
                Ok(())
            }
            Pat::LitStr(_) => {
                if *scrut_ty != Ty::Str && !ty_has_error(scrut_ty) {
                    self.err(
                        "E0201",
                        e_span,
                        format!(
                            "string pattern needs a String scrutinee, found {}",
                            scrut_ty.name()
                        ),
                        None,
                    );
                    return Err(());
                }
                Ok(())
            }
            Pat::Bind(name, span) => {
                if self
                    .locals
                    .last()
                    .map(|m| m.contains_key(name))
                    .unwrap_or(false)
                {
                    self.err(
                        "E0401",
                        *span,
                        format!("duplicate binding `{}` in the same pattern", name),
                        None,
                    );
                    return Err(());
                }
                self.locals.last_mut().unwrap().insert(
                    name.clone(),
                    Local {
                        ty: scrut_ty.clone(),
                        mutable: false,
                        dim: scrut_dim.clone(),
                        is_param: false,
                                        inferred_perm: false,
                    },
                );
                Ok(())
            }
            Pat::Variant {
                ty,
                variant,
                span,
                sub,
            } => {
                // Poisoned scrutinee: declare bindings as poison and stay
                // silent (bodies still check; their uses stay silent too).
                if ty_has_error(scrut_ty) {
                    self.declare_error_binds(pat);
                    return Ok(());
                }
                // Resolve the enum: qualified must match, bare resolves via scrutinee.
                // `Option`/`Result`/`Missing` (builtin generics) resolve structurally.
                let ename = match ty {
                    Some(t) if t == "Option" || t == "Result" || t == "Missing" => t.clone(),
                    Some(t) => {
                        if let Some(q) = self.resolve_type(t).filter(|q| self.enums.contains_key(q))
                        {
                            q
                        } else {
                            self.err(
                                "E0401",
                                *span,
                                format!("unknown type `{}` in pattern", t),
                                None,
                            );
                            return Err(());
                        }
                    }
                    None => match scrut_ty {
                        Ty::Enum(n) => n.clone(),
                        Ty::Generic { base, .. }
                            if base == "Option" || base == "Result" || base == "Missing" =>
                        {
                            base.clone()
                        }
                        _ => {
                            self.err(
                                "E0201",
                                *span,
                                format!(
                                    "bare variant pattern `{}` needs an enum scrutinee, found {}",
                                    variant,
                                    scrut_ty.name()
                                ),
                                Some("qualify it as `Type::{}`".into()),
                            );
                            return Err(());
                        }
                    },
                };
                let payload: Vec<Ty> = match self.enums.get(&ename).cloned() {
                    Some(d) => match d.variants.iter().find(|(v, _)| v == variant) {
                        Some((_, p)) => p.clone(),
                        None => {
                            self.err(
                                "E0401",
                                *span,
                                format!("unknown variant `{}::{}`", ename, variant),
                                None,
                            );
                            return Err(());
                        }
                    },
                    None => {
                        // Builtin generic payloads (sema guarantees instantiation).
                        match (ename.as_str(), variant.as_str(), scrut_ty) {
                            ("Option", "Some", Ty::Generic { args, .. }) if args.len() == 1 => {
                                vec![args[0].clone()]
                            }
                            ("Option", "None", Ty::Generic { args, .. }) if args.len() == 1 => {
                                vec![]
                            }
                            ("Missing", "Present", Ty::Generic { args, .. }) if args.len() == 1 => {
                                vec![args[0].clone()]
                            }
                            ("Missing", "Missing", Ty::Generic { args, .. }) if args.len() == 1 => {
                                vec![]
                            }
                            ("Result", "Ok", Ty::Generic { args, .. }) if args.len() == 2 => {
                                vec![args[0].clone()]
                            }
                            ("Result", "Err", Ty::Generic { args, .. }) if args.len() == 2 => {
                                vec![args[1].clone()]
                            }
                            _ => {
                                self.err(
                                    "E0401",
                                    *span,
                                    format!("unknown variant `{}::{}`", ename, variant),
                                    None,
                                );
                                return Err(());
                            }
                        }
                    }
                };
                // Qualified patterns must name the scrutinee's own type.
                match scrut_ty {
                    Ty::Enum(sn) if *sn != ename => {
                        self.err(
                            "E0201",
                            *span,
                            format!(
                                "pattern on `{}` cannot match scrutinee of type `{}`",
                                ename, sn
                            ),
                            None,
                        );
                        return Err(());
                    }
                    Ty::Generic { base, .. } if base != &ename => {
                        self.err(
                            "E0201",
                            *span,
                            format!(
                                "pattern on `{}` cannot match scrutinee of type {}",
                                ename,
                                scrut_ty.name()
                            ),
                            None,
                        );
                        return Err(());
                    }
                    _ => {}
                }
                if sub.len() != payload.len() {
                    self.err(
                        "E0201",
                        *span,
                        format!(
                            "variant `{}::{}` takes {} sub-patterns, found {}",
                            ename,
                            variant,
                            payload.len(),
                            sub.len()
                        ),
                        None,
                    );
                    return Err(());
                }
                for (sp, pt) in sub.iter().zip(payload.iter()) {
                    self.check_pat(sp, pt, &Dim::dimensionless(), e_span)?;
                }
                Ok(())
            }
            Pat::Struct { name, fields } => {
                if ty_has_error(scrut_ty) {
                    self.declare_error_binds(pat);
                    return Ok(());
                }
                let qname = self.resolve_type(name);
                let def = match qname.as_ref().and_then(|q| self.structs.get(q)).cloned() {
                    Some(d) => d,
                    None => {
                        self.err(
                            "E0401",
                            e_span,
                            format!("unknown struct `{}` in pattern", name),
                            None,
                        );
                        return Err(());
                    }
                };
                if *scrut_ty != Ty::Struct(qname.clone().unwrap_or_else(|| name.clone())) {
                    self.err(
                        "E0201",
                        e_span,
                        format!(
                            "struct pattern on `{}` cannot match scrutinee of type {}",
                            name,
                            scrut_ty.name()
                        ),
                        None,
                    );
                    return Err(());
                }
                for (fname, sub) in fields {
                    match def.fields.iter().find(|(f, _)| f == fname) {
                        None => {
                            self.err(
                                "E0401",
                                e_span,
                                format!("unknown field `{}.{}` in pattern", name, fname),
                                None,
                            );
                            return Err(());
                        }
                        Some((_, fty)) => {
                            match sub {
                                None => {
                                    // `x` shorthand binds the field.
                                    if self
                                        .locals
                                        .last()
                                        .map(|m| m.contains_key(fname))
                                        .unwrap_or(false)
                                    {
                                        self.err(
                                            "E0401",
                                            e_span,
                                            format!(
                                                "duplicate binding `{}` in the same pattern",
                                                fname
                                            ),
                                            None,
                                        );
                                        return Err(());
                                    }
                                    self.locals.last_mut().unwrap().insert(
                                        fname.clone(),
                                        Local {
                                            ty: fty.clone(),
                                            mutable: false,
                                            dim: Dim::dimensionless(),
                                            is_param: false,
                                                                                inferred_perm: false,
                                        },
                                    );
                                }
                                Some(p) => {
                                    self.check_pat(p, fty, &Dim::dimensionless(), e_span)?;
                                }
                            }
                        }
                    }
                }
                Ok(())
            }
            Pat::Or(alts) => {
                // Every alternative must bind exactly the same names/types.
                let mut first: Option<Vec<(String, Ty, Dim)>> = None;
                for a in alts {
                    let before: Vec<String> = self
                        .locals
                        .last()
                        .map(|m| m.keys().cloned().collect())
                        .unwrap_or_default();
                    self.check_pat(a, scrut_ty, scrut_dim, e_span)?;
                    let mut got: Vec<(String, Ty, Dim)> = self
                        .locals
                        .last()
                        .map(|m| {
                            m.iter()
                                .filter(|(k, _)| !before.contains(k))
                                .map(|(k, v)| (k.clone(), v.ty.clone(), v.dim.clone()))
                                .collect()
                        })
                        .unwrap_or_default();
                    got.sort_by(|a, b| a.0.cmp(&b.0));
                    match &first {
                        None => first = Some(got.clone()),
                        Some(f) => {
                            if *f != got {
                                self.err(
                                    "E0201",
                                    e_span,
                                    "`|` alternatives must bind the same names with the same types",
                                    None,
                                );
                                return Err(());
                            }
                        }
                    }
                    // Remove this alternative's bindings; the merged set is
                    // declared after the loop so later arms start clean.
                    if let Some(scope) = self.locals.last_mut() {
                        for (k, _, _) in &got {
                            scope.remove(k);
                        }
                    }
                }
                if let Some(bindings) = first {
                    if let Some(scope) = self.locals.last_mut() {
                        for (k, t, d) in bindings {
                            scope.insert(
                                k,
                                Local {
                                    ty: t,
                                    mutable: false,
                                    dim: d,
                                    is_param: false,
                                                                inferred_perm: false,
                                },
                            );
                        }
                    }
                }
                Ok(())
            }
        }
    }

    /// Shape-only coverage (literals false, binds/wilds true, recurse).
    fn pat_shape_covers(&self, pat: &Pat) -> bool {
        match pat {
            Pat::Wild => true,
            Pat::Bind(_, _) => true,
            Pat::Variant { sub, .. } => sub.iter().all(|p| self.pat_shape_covers(p)),
            Pat::Struct { fields, .. } => fields.iter().all(|(_, sub)| {
                sub.as_ref()
                    .map(|p| self.pat_shape_covers(p))
                    .unwrap_or(true)
            }),
            Pat::Or(alts) => alts.iter().all(|a| self.pat_shape_covers(a)),
            _ => false,
        }
    }

    /// Missing coverage descriptions for E0204, or empty when exhaustive.
    fn missing_coverage(&self, scrut_ty: &Ty, arms: &[(Pat, bool)]) -> Vec<String> {
        // Any unguarded wildcard/binding covers everything.
        for (p, guarded) in arms {
            if !guarded {
                match p {
                    Pat::Wild => return vec![],
                    Pat::Bind(_, _) => return vec![],
                    Pat::Or(alts)
                        if alts
                            .iter()
                            .any(|a| matches!(a, Pat::Wild | Pat::Bind(_, _))) =>
                    {
                        return vec![]
                    }
                    _ => {}
                }
            }
        }
        match scrut_ty {
            Ty::Bool => {
                let mut missing = vec![];
                let has = |b: bool| {
                    arms.iter().any(|(p, g)| {
                        !g && matches!(p, Pat::LitBool(v) if *v == b)
                            || !g && matches!(p, Pat::Or(alts) if alts.iter().any(|a| matches!(a, Pat::LitBool(v) if *v == b)))
                    })
                };
                if !has(true) {
                    missing.push("true".to_string());
                }
                if !has(false) {
                    missing.push("false".to_string());
                }
                missing
            }
            Ty::Generic { base, .. }
                if base == "Option" || base == "Result" || base == "Missing" =>
            {
                let variants: Vec<(&str, usize)> = if base == "Option" {
                    vec![("Some", 1), ("None", 0)]
                } else if base == "Missing" {
                    vec![("Present", 1), ("Missing", 0)]
                } else {
                    vec![("Ok", 1), ("Err", 1)]
                };
                variants
                    .iter()
                    .filter(|(v, arity)| {
                        !arms
                            .iter()
                            .any(|(p, g)| !g && self.pat_covers_generic(p, base, v, *arity))
                    })
                    .map(|(v, _)| format!("{}(_)", v))
                    .collect()
            }
            Ty::Enum(n) => match self.enums.get(n) {
                Some(def) => def
                    .variants
                    .iter()
                    .filter(|(v, pts)| {
                        !arms
                            .iter()
                            .any(|(p, g)| !g && self.pat_covers_variant(p, n, v, pts.len()))
                    })
                    .map(|(v, _)| format!("{}::{}(_)", n, v))
                    .collect(),
                None => vec!["`_`".to_string()],
            },
            _ => vec!["`_`".to_string()],
        }
    }

    /// Does unguarded pattern `p` cover a builtin-generic variant
    /// (`Some`/`None`, `Ok`/`Err`)? Qualified must name the same base.
    fn pat_covers_generic(&self, p: &Pat, base: &str, vname: &str, arity: usize) -> bool {
        match p {
            Pat::Variant {
                ty, variant, sub, ..
            } => {
                let matches_ty = match ty {
                    Some(t) => t == base,
                    None => true,
                };
                matches_ty
                    && variant == vname
                    && sub.len() == arity
                    && sub.iter().all(|s| self.pat_shape_covers(s))
            }
            Pat::Or(alts) => alts
                .iter()
                .any(|a| self.pat_covers_generic(a, base, vname, arity)),
            _ => false,
        }
    }

    /// Does unguarded pattern `p` cover enum variant `v` (arity checked)?
    fn pat_covers_variant(&self, p: &Pat, ename: &str, vname: &str, arity: usize) -> bool {
        match p {
            Pat::Variant {
                ty, variant, sub, ..
            } => {
                let matches_ty = match ty {
                    // Qualified arm types resolve through the current module +
                    // imports before comparing (checked for validity already).
                    Some(t) => self.resolve_type(t).as_deref() == Some(ename),
                    None => true, // bare resolves to the scrutinee enum (checked)
                };
                matches_ty
                    && variant == vname
                    && sub.len() == arity
                    && sub.iter().all(|s| self.pat_shape_covers(s))
            }
            Pat::Or(alts) => alts
                .iter()
                .any(|a| self.pat_covers_variant(a, ename, vname, arity)),
            _ => false,
        }
    }

    /// Check a match (statement or value). Returns the match type for value
    /// position; statement position requires Unit arms.
    fn check_match(
        &mut self,
        scrutinee: &Expr,
        arms: &[MatchArm],
        span: Span,
        ret_ty: &Ty,
        value: bool,
    ) -> (Ty, Dim) {
        let saved_exp = self.expected.take();
        let st = self.check_expr(scrutinee);
        // Hopeless category error (e.g. `5 ?? 6` desugar): variant patterns
        // against a concrete non-enum scrutinee can never match. Diagnose
        // once and poison instead of cascading per-arm errors.
        let hopeless = match &st {
            Ty::Int32 | Ty::Int64 | Ty::Float64 | Ty::Bool | Ty::Str | Ty::Unit | Ty::Struct(_) => {
                true
            }
            Ty::Generic { base, .. } => {
                base == "Vec"
                    || base == "Mat"
                    || base == "Factor"
                    || bounded_vec_cap(base).is_some()
                    || bounded_str_cap(base).is_some()
            }
            _ => false,
        };
        if hopeless && arms.iter().any(|a| matches!(&a.pat, Pat::Variant { .. })) {
            self.err(
                "E0201",
                span,
                format!("cannot match on {} with variant patterns", st.name()),
                Some("match on an enum, `Option`, `Result`, or `Missing` value".into()),
            );
            self.expected = saved_exp;
            return (Ty::Error, Dim::dimensionless());
        }
        let mut first_ty: Option<Ty> = None;
        let mut first_dim: Option<Dim> = None;
        let mut result = Ty::Unit;
        for arm in arms {
            self.locals.push(HashMap::new());
            let sdim = self.dim_of(scrutinee.id);
            let ok = self.check_pat(&arm.pat, &st, &sdim, span).is_ok();
            if let Some(g) = &arm.guard {
                let gt = self.check_expr(g);
                if gt != Ty::Bool && !ty_has_error(&gt) {
                    self.err(
                        "E0201",
                        g.span,
                        format!("match guard must be `Bool`, found {}", gt.name()),
                        None,
                    );
                }
            }
            if value {
                self.expected = saved_exp.clone();
                let _ = self.check_block_expr(&arm.body);
                self.expected = None;
            } else {
                let (bt, bflow) = self.check_block(&arm.body, ret_ty);
                if matches!(bflow, Flow::Normal) && bt != Ty::Unit && !ty_has_error(&bt) {
                    self.err(
                        "E0201",
                        arm.body.span,
                        "statement `match` arms must evaluate to `()`",
                        Some("add `;` or restructure with a value `match`".into()),
                    );
                }
            }
            // Arm value type (value position): block tail or Unit.
            // First arm's dimension wins (codegen converts the rest).
            if value && ok {
                let at = self.types.get(&arm.body.id).cloned().unwrap_or(Ty::Unit);
                match &first_ty {
                    None => {
                        first_ty = Some(at.clone());
                        result = at;
                        first_dim = Some(self.dim_of(arm.body.id));
                    }
                    Some(f) => {
                        if *f != at && !ty_has_error(f) && !ty_has_error(&at) {
                            self.err(
                                "E0201",
                                arm.span,
                                format!("`match` arms disagree: {} vs {}", f.name(), at.name()),
                                None,
                            );
                        }
                        if let Some(fd) = &first_dim {
                            // Literal tails pin silently to the first arm.
                            let pinned = match &arm.body.tail {
                                Some(t) if Self::is_dimless_literal(t) => {
                                    self.set_dim(t.id, fd.clone());
                                    true
                                }
                                _ => false,
                            };
                            if !pinned {
                                let ad = self.dim_of(arm.body.id);
                                if !fd.same_dim(&ad) {
                                    self.err(
                                        "E0201",
                                        arm.span,
                                        format!(
                                            "`match` arms disagree in dimension: {} vs {}",
                                            fd.display(),
                                            ad.display()
                                        ),
                                        Some("dimensions must agree; convert explicitly".into()),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            self.locals.pop();
        }
        self.expected = saved_exp;
        if value {
            let cov: Vec<(Pat, bool)> = arms
                .iter()
                .map(|a| (a.pat.clone(), a.guard.is_some()))
                .collect();
            let missing = self.missing_coverage(&st, &cov);
            if !missing.is_empty() && !ty_has_error(&st) {
                self.err(
                    "E0204",
                    span,
                    format!(
                        "non-exhaustive `match` on {} (missing: {})",
                        st.name(),
                        missing.join(", ")
                    ),
                    Some("add a `_` arm".into()),
                );
            }
        }
        if value {
            // Borrow-position matches clone arm values into the result
            // slot: record the type so its clone helper is emitted.
            self.record_ty(&result);
            (result, first_dim.unwrap_or_else(Dim::dimensionless))
        } else {
            (Ty::Unit, Dim::dimensionless())
        }
    }

    /// `Vec` method resolution (0.1.0 subset; closures/slices deferred).
    /// Mutating methods take the vec by exclusive use and return the updated
    /// value (`v = v.push(x)`); reads never alias the buffer (get clones).
    /// Check one integer-typed argument (Int32/Int64) and report `E0201`
    /// otherwise. Shared by the `Vec` index/size methods.
    fn check_int_arg(&mut self, e: &Expr, what: &str) {
        let at = self.check_expr(e);
        if !matches!(at, Ty::Int32 | Ty::Int64) && !ty_has_error(&at) {
            self.err(
                "E0201",
                e.span,
                format!("`{}` expects an integer, found {}", what, at.name()),
                None,
            );
        }
    }

    /// Check one argument against the receiver's element type. Pins bare
    /// numeric literals to `elem` so `v.insert(0, 1)` works for `Vec<Int64>`.
    fn check_elem_arg(&mut self, e: &Expr, elem: &Ty, what: &str) {
        let saved = self.expected.clone();
        self.expected = Some(elem.clone());
        let at = self.check_expr(e);
        self.expected = saved;
        if at != *elem && !ty_has_error(&at) && !ty_has_error(elem) {
            self.err(
                "E0201",
                e.span,
                format!("`{}` expects {}, found {}", what, elem.name(), at.name()),
                None,
            );
        }
    }

    /// `Arena<T>` methods (Phase 2). Handles are `Idx<T>`, not addresses.
    fn check_arena_method(
        &mut self,
        span: Span,
        elem: &Ty,
        method: &str,
        method_span: Span,
        args: &[Expr],
    ) -> Ty {
        let idx_ty = Ty::Generic {
            base: "Idx".to_string(),
            args: vec![elem.clone()],
        };
        let unit = Ty::Unit;
        let _ = span;
        let opt_of = |t: Ty| Ty::Generic {
            base: "Option".to_string(),
            args: vec![t],
        };
        let vec_of = |t: Ty| Ty::Generic {
            base: "Vec".to_string(),
            args: vec![t],
        };
        match method {
            "alloc" => {
                self.check_alloc_effect(method_span, "`Arena.alloc` allocation");
                if args.len() != 1 {
                    self.err("E0201", method_span, "`alloc` takes exactly 1 argument", None);
                    return idx_ty;
                }
                self.check_elem_arg(&args[0], elem, "alloc");
                self.record_ty(&idx_ty);
                idx_ty
            }
            "get" => {
                if args.len() != 1 {
                    self.err("E0201", method_span, "`get` takes exactly 1 argument", None);
                    return opt_of(elem.clone());
                }
                let at = self.check_expr(&args[0]);
                if at != idx_ty && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`get` expects {}, found {}", idx_ty.name(), at.name()),
                        None,
                    );
                }
                let t = opt_of(elem.clone());
                self.record_ty(&t);
                t
            }
            "set" => {
                if args.len() != 2 {
                    self.err("E0201", method_span, "`set` takes exactly 2 arguments", None);
                    return Ty::Bool;
                }
                let at = self.check_expr(&args[0]);
                if at != idx_ty && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`set` expects {}, found {}", idx_ty.name(), at.name()),
                        None,
                    );
                }
                self.check_elem_arg(&args[1], elem, "set");
                Ty::Bool
            }
            "free" | "is_valid" => {
                let arity = 1;
                if args.len() != arity {
                    self.err(
                        "E0201",
                        method_span,
                        format!("`{}` takes exactly 1 argument", method),
                        None,
                    );
                    return Ty::Bool;
                }
                let at = self.check_expr(&args[0]);
                if at != idx_ty && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`{}` expects {}, found {}", method, idx_ty.name(), at.name()),
                        None,
                    );
                }
                Ty::Bool
            }
            "len" => {
                if !args.is_empty() {
                    self.err("E0201", method_span, "`len` takes no arguments", None);
                }
                Ty::Int64
            }
            "clear" => {
                if !args.is_empty() {
                    self.err("E0201", method_span, "`clear` takes no arguments", None);
                }
                unit
            }
            "iter" => {
                if !args.is_empty() {
                    self.err("E0201", method_span, "`iter` takes no arguments", None);
                }
                let t = vec_of(elem.clone());
                self.record_ty(&t);
                t
            }
            "update" => {
                if args.len() != 2 {
                    self.err("E0201", method_span, "`update` takes exactly 2 arguments", None);
                    return Ty::Bool;
                }
                let at = self.check_expr(&args[0]);
                if at != idx_ty && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`update` expects {}, found {}", idx_ty.name(), at.name()),
                        None,
                    );
                }
                let Some((ps, r)) =
                    self.fun_value_sig(&args[1], "update", 1, std::slice::from_ref(elem))
                else {
                    return Ty::Error;
                };
                if ps.len() != 1 || ps[0] != *elem || r != *elem {
                    self.err(
                        "E0201",
                        args[1].span,
                        format!(
                            "`update` needs a 1-argument {} -> {} function, found ({}) -> {}",
                            elem.name(),
                            elem.name(),
                            ps.iter().map(|t| t.name()).collect::<Vec<_>>().join(", "),
                            r.name()
                        ),
                        None,
                    );
                    return Ty::Error;
                }
                Ty::Bool
            }
            _ => {
                self.err(
                    "E0401",
                    method_span,
                    format!(
                        "unknown method `{}` (available on Arena: alloc, get, set, update, free, is_valid, len, clear, iter)",
                        method
                    ),
                    None,
                );
                Ty::Error
            }
        }
    }

    /// `Idx<T>` methods: plain slot/generation access.
    fn check_idx_method(
        &mut self,
        _span: Span,
        _elem: &Ty,
        method: &str,
        method_span: Span,
        args: &[Expr],
    ) -> Ty {
        match method {
            "slot" | "generation" => {
                if !args.is_empty() {
                    self.err(
                        "E0201",
                        method_span,
                        format!("`{}` takes no arguments", method),
                        None,
                    );
                }
                Ty::Int64
            }
            _ => {
                self.err(
                    "E0401",
                    method_span,
                    format!(
                        "unknown method `{}` (available on Idx: slot, generation)",
                        method
                    ),
                    None,
                );
                Ty::Error
            }
        }
    }

    fn expect_one_int_arg(&mut self, args: &[Expr], name: &str, method_span: Span) -> bool {
        if args.len() != 1 { self.err("E0201", method_span, format!("`{}` takes exactly 1 argument", name), None); return false; }
        let at = self.check_expr(&args[0]);
        if !matches!(at, Ty::Int32 | Ty::Int64) && !ty_has_error(&at) { self.err("E0201", args[0].span, format!("`{}` expects an integer offset, found {}", name, at.name()), None); }
        true
    }
    fn expect_int_args(&mut self, args: &[Expr], method_span: Span, name: &str) {
        for a in args { let at = self.check_expr(a); if !matches!(at, Ty::Int32 | Ty::Int64) && !ty_has_error(&at) { self.err("E0201", a.span, format!("`{}` expects Int bounds, found {}", name, at.name()), None); } }
        let _ = method_span;
    }

    /// `Bytes` methods (Phase 4): a non-Copy byte string with checked
    /// little-endian readers. Nothing traps on malformed input except
    /// `byte_at`, which mirrors `String::byte_at` (OOB trap); `le_*` return
    /// `Option` when there aren't enough bytes.
    fn check_bytes_method(
        &mut self,
        _span: Span,
        method: &str,
        method_span: Span,
        args: &[Expr],
    ) -> Ty {
        let opt = |t: Ty| Ty::Generic {
            base: "Option".to_string(),
            args: vec![t],
        };

        match method {
            "len" => {
                if !args.is_empty() {
                    self.err("E0201", method_span, "`len` takes no arguments", None);
                }
                Ty::Int64
            }
            "byte_at" => {
                if !self.expect_one_int_arg(args, "byte_at", method_span) {
                    return Ty::Int64;
                }
                Ty::Int64
            }
            // `get`/`u8` and the fixed-width checked LE readers.
            "get" | "u8" | "u16_le" | "u32_le" | "u64_le" | "i32_le" | "i64_le" => {
                if !self.expect_one_int_arg(args, method, method_span) {
                    return opt(Ty::Int64);
                }
                opt(Ty::Int64)
            }
            "f32_le" | "f64_le" => {
                if !self.expect_one_int_arg(args, method, method_span) {
                    return opt(Ty::Float64);
                }
                opt(Ty::Float64)
            }
            "slice" => {
                // `b.slice(lo, hi) -> Bytes` (half-open, clamped).
                if args.len() != 2 {
                    self.err("E0201", method_span, "`slice` takes exactly 2 arguments", None);
                    return Ty::Generic { base: "Bytes".to_string(), args: vec![] };
                }
                self.expect_int_args(args, method_span, "slice");
                Ty::Generic { base: "Bytes".to_string(), args: vec![] }
            }
            "view" => {
                // `b.view(lo, hi) -> BytesView` (zero-copy, loan-tracked, clamped).
                if args.len() != 2 {
                    self.err("E0201", method_span, "`view` takes exactly 2 arguments (lo, hi)", None);
                    return Ty::Generic { base: "BytesView".to_string(), args: vec![] };
                }
                for a in args {
                    let at = self.check_expr(a);
                    if !matches!(at, Ty::Int32 | Ty::Int64) && !ty_has_error(&at) {
                        self.err("E0201", a.span, format!("`view` expects Int bounds, found {}", at.name()), None);
                    }
                }
                Ty::Generic { base: "BytesView".to_string(), args: vec![] }
            }
            "to_string" => {
                if !args.is_empty() {
                    self.err("E0201", method_span, "`to_string` takes no arguments", None);
                }
                let t = Ty::Generic {
                    base: "Result".to_string(),
                    args: vec![Ty::Str, Ty::Str],
                };
                self.record_ty(&t);
                t
            }
            "write_u8" | "write_u16_le" | "write_u32_le" | "write_u64_le" => {
                // `b.write_u8(value, at) -> Bool`; bounds-checked, overwrites
                // an existing byte/word (never grows the buffer).
                if args.len() != 2 {
                    self.err("E0201", method_span, format!("`{}` takes exactly 2 arguments", method), None);
                    return Ty::Bool;
                }
                for a in args {
                    let at = self.check_expr(a);
                    if !matches!(at, Ty::Int32 | Ty::Int64) && !ty_has_error(&at) {
                        self.err("E0201", a.span, format!("`{}` expects integer arguments, found {}", method, at.name()), None);
                    }
                }
                Ty::Bool
            }
            "le_u32" | "le_i32" | "le_f64" => {
                // Legacy aliases kept for compatibility.
                if !self.expect_one_int_arg(args, method, method_span) {
                    return Ty::Unit;
                }
                let inner = if method == "le_f64" { Ty::Float64 } else { Ty::Int32 };
                let t = opt(inner);
                self.record_ty(&t);
                t
            }
            _ => {
                self.err(
                    "E0401",
                    method_span,
                    format!(
                        "unknown method `{}` (available on Bytes: len, get, u8, u16_le, u32_le, u64_le, i32_le, i64_le, f32_le, f64_le, slice, view, to_string, write_u8, write_u16_le, write_u32_le, write_u64_le)",
                        method
                    ),
                    None,
                );
                Ty::Error
            }
        }
    }

    fn check_simd_method(
        &mut self,
        base: &str,
        _span: Span,
        method: &str,
        method_span: Span,
        args: &[Expr],
    ) -> Ty {
        let elem = if base == "F64x4" { Ty::Float64 } else { Ty::Int32 };
        let simd = Ty::Generic {
            base: base.to_string(),
            args: vec![],
        };
        let vec_of = |t: Ty| Ty::Generic {
            base: "Vec".to_string(),
            args: vec![t],
        };
        match method {
            "load" => {
                // `x.load(&v, at) -> Option<Self>`; bounds-checked.
                if args.len() != 2 {
                    self.err("E0201", method_span, "`load` takes exactly 2 arguments", None);
                    return Ty::Error;
                }
                let vt = self.check_expr(&args[0]);
                let want = vec_of(elem.clone());
                let ok = matches!(&vt, Ty::Reference { inner, .. } if **inner == want);
                if !ok && !ty_has_error(&vt) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`load` expects &Vec<{}>, found {}", elem.name(), vt.name()),
                        Some("pass `&v`".into()),
                    );
                }
                self.check_int_arg(&args[1], "load");
                let opt = Ty::Generic {
                    base: "Option".to_string(),
                    args: vec![simd],
                };
                self.record_ty(&opt);
                opt
            }
            "store" => {
                // `x.store(&mut v, at) -> Bool`; bounds-checked.
                if args.len() != 2 {
                    self.err("E0201", method_span, "`store` takes exactly 2 arguments", None);
                    return Ty::Error;
                }
                let vt = self.check_expr(&args[0]);
                let want = vec_of(elem.clone());
                let ok = matches!(&vt, Ty::Reference { mutable: true, inner, .. } if **inner == want);
                if !ok && !ty_has_error(&vt) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`store` expects &mut Vec<{}>, found {}", elem.name(), vt.name()),
                        Some("pass `&mut v`".into()),
                    );
                }
                self.check_int_arg(&args[1], "store");
                // Ensure Option<Self> inst exists so codegen emits load/store helpers.
                let self_ty = Ty::Generic { base: base.to_string(), args: vec![] };
                let opt = Ty::Generic { base: "Option".to_string(), args: vec![self_ty] };
                self.record_ty(&opt);
                Ty::Bool
            }
            "sum" | "min" | "max" => {
                if !args.is_empty() {
                    self.err("E0201", method_span, format!("`{}` takes no arguments", method), None);
                }
                elem
            }
            _ => {
                self.err(
                    "E0401",
                    method_span,
                    format!(
                        "unknown method `{}` (available on {}: load, store, sum, min, max)",
                        method, base
                    ),
                    None,
                );
                Ty::Error
            }
        }
    }

    /// `FileHandle` methods: positioned read/write via pread/pwrite
    /// (receiver borrow, never moves the handle) and `close()` which
    /// zeroes the slot through the borrow (interior, like `Bytes`
    /// writes). Scope-exit drop also closes (codegen drop helper).
    fn check_file_handle_method(
        &mut self,
        _span: Span,
        method: &str,
        method_span: Span,
        args: &[Expr],
    ) -> Ty {
        let res_str = Ty::Generic {
            base: "Result".to_string(),
            args: vec![Ty::Str, Ty::Str],
        };
        let res_int = Ty::Generic {
            base: "Result".to_string(),
            args: vec![Ty::Int64, Ty::Str],
        };
        match method {
            "read_at" => {
                if args.len() != 2 {
                    self.err("E0201", method_span, "`read_at` takes exactly 2 arguments (lo, len)", None);
                    return res_str;
                }
                self.expect_int_args(args, method_span, "read_at");
                res_str
            }
            "write_at" => {
                if args.len() != 2 {
                    self.err("E0201", method_span, "`write_at` takes exactly 2 arguments (lo, data)", None);
                    return res_int;
                }
                let lt = self.check_expr(&args[0]);
                if lt != Ty::Int64 && lt != Ty::Int32 && !ty_has_error(&lt) {
                    self.err("E0201", args[0].span, format!("`write_at` expects Int64 offset, found {}", lt.name()), None);
                }
                let dt = self.check_expr(&args[1]);
                if dt != Ty::Str && !ty_has_error(&dt) {
                    self.err("E0201", args[1].span, format!("`write_at` expects String data, found {}", dt.name()), None);
                }
                res_int
            }
            "close" => {
                if !args.is_empty() {
                    self.err("E0201", method_span, "`close` takes no arguments", None);
                }
                res_int
            }
            _ => {
                self.err("E0401", method_span, format!("unknown method `{}` (available on FileHandle: read_at, write_at, close)", method), None);
                Ty::Error
            }
        }
    }

    /// `MappedFile` methods: `len()` and clamped `view(lo, hi)` (the
    /// view is loan-tracked in ownership.rs like `Bytes::view`).
    fn check_mapped_file_method(
        &mut self,
        _span: Span,
        method: &str,
        method_span: Span,
        args: &[Expr],
    ) -> Ty {
        match method {
            "len" => {
                if !args.is_empty() {
                    self.err("E0201", method_span, "`len` takes no arguments", None);
                }
                Ty::Int64
            }
            "view" => {
                if args.len() != 2 {
                    self.err("E0201", method_span, "`view` takes exactly 2 arguments (lo, hi)", None);
                    return Ty::Generic { base: "BytesView".to_string(), args: vec![] };
                }
                for a in args {
                    let at = self.check_expr(a);
                    if !matches!(at, Ty::Int32 | Ty::Int64) && !ty_has_error(&at) {
                        self.err("E0201", a.span, format!("`view` expects Int bounds, found {}", at.name()), None);
                    }
                }
                Ty::Generic { base: "BytesView".to_string(), args: vec![] }
            }
            _ => {
                self.err("E0401", method_span, format!("unknown method `{}` (available on MappedFile: len, view)", method), None);
                Ty::Error
            }
        }
    }

    /// `BytesView` methods (Phase 4/9.3): zero-copy, non-owning view into Bytes.
    fn check_bytesview_method(&mut self, _span: Span, method: &str, method_span: Span, args: &[Expr]) -> Ty {
        let opt = |t: Ty| Ty::Generic { base: "Option".to_string(), args: vec![t] };
        match method {
            "len" => { if !args.is_empty() { self.err("E0201", method_span, "`len` takes no arguments", None); } Ty::Int64 }
            "get" | "u8" | "u16_le" | "u32_le" | "u64_le" | "i32_le" | "i64_le" => { if !self.expect_one_int_arg(args, method, method_span) { return opt(Ty::Int64); } opt(Ty::Int64) }
            "f32_le" | "f64_le" => { if !self.expect_one_int_arg(args, method, method_span) { return opt(Ty::Float64); } opt(Ty::Float64) }
            "slice" => {
                if args.len() != 2 { self.err("E0201", method_span, "`slice` takes exactly 2 arguments", None); return Ty::Generic { base: "BytesView".into(), args: vec![] }; }
                self.expect_int_args(args, method_span, "slice");
                Ty::Generic { base: "BytesView".into(), args: vec![] }
            }
            "to_bytes" => { if !args.is_empty() { self.err("E0201", method_span, "`to_bytes` takes no arguments", None); } Ty::Generic { base: "Bytes".into(), args: vec![] } }
            "to_string" => { if !args.is_empty() { self.err("E0201", method_span, "`to_string` takes no arguments", None); } let t = Ty::Generic { base: "Result".into(), args: vec![Ty::Str, Ty::Str] }; self.record_ty(&t); t }
            _ => { self.err("E0401", method_span, format!("unknown method `{}` (available on BytesView: len, get, u8, u16_le, u32_le, u64_le, i32_le, i64_le, f32_le, f64_le, slice, to_bytes, to_string)", method), None); Ty::Error }
        }
    }

    fn check_vec_method(
        &mut self,
        span: Span,
        elem: &Ty,
        method: &str,
        method_span: Span,
        args: &[Expr],
    ) -> Ty {
        // Numeric kernel element types (Float64 + ints; mixed rejected).
        let num = matches!(elem, Ty::Float64 | Ty::Int32 | Ty::Int64);
        let shape_err = Ty::Struct("ShapeError".to_string());
        let vec_of = |t: Ty| Ty::Generic {
            base: "Vec".to_string(),
            args: vec![t],
        };
        let opt_of = |t: Ty| Ty::Generic {
            base: "Option".to_string(),
            args: vec![t],
        };
        let res_of = |t: Ty| Ty::Generic {
            base: "Result".to_string(),
            args: vec![t, shape_err.clone()],
        };
        match method {
            "len" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`len` takes no arguments", None);
                }
                Ty::Int64
            }
            "capacity" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`capacity` takes no arguments", None);
                }
                Ty::Int64
            }
            "reserve" => {
                if args.len() != 1 {
                    self.err("E0201", span, "`reserve` takes exactly 1 argument", None);
                    return Ty::Unit;
                }
                let at = self.check_expr(&args[0]);
                if !matches!(at, Ty::Int32 | Ty::Int64) && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`reserve` expects an integer count, found {}", at.name()),
                        None,
                    );
                }
                Ty::Unit
            }
            "resize" => {
                if args.len() != 2 {
                    self.err("E0201", span, "`resize` takes exactly 2 arguments", None);
                    return Ty::Unit;
                }
                let nat = self.check_expr(&args[0]);
                if !matches!(nat, Ty::Int32 | Ty::Int64) && !ty_has_error(&nat) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`resize` expects an integer count, found {}", nat.name()),
                        None,
                    );
                }
                let vt = self.check_expr(&args[1]);
                if !ty_has_error(&vt) && !is_copy_ty(elem, &self.structs, &self.enums, &self.hooked) {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "`resize` requires a copyable element type, found Vec<{}>",
                            elem.name()
                        ),
                        Some("use `copy_from` or rebuild the vector for owned elements".into()),
                    );
                } else if vt != *elem && !ty_has_error(&vt) && !ty_has_error(elem) {
                    self.err(
                        "E0201",
                        args[1].span,
                        format!("`resize` expects {}, found {}", elem.name(), vt.name()),
                        None,
                    );
                }
                Ty::Unit
            }
            "fill" => {
                if args.len() != 1 {
                    self.err("E0201", span, "`fill` takes exactly 1 argument", None);
                    return Ty::Unit;
                }
                let vt = self.check_expr(&args[0]);
                if !ty_has_error(&vt) && !is_copy_ty(elem, &self.structs, &self.enums, &self.hooked) {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "`fill` requires a copyable element type, found Vec<{}>",
                            elem.name()
                        ),
                        Some("use `copy_from` or rebuild the vector for owned elements".into()),
                    );
                } else if vt != *elem && !ty_has_error(&vt) && !ty_has_error(elem) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`fill` expects {}, found {}", elem.name(), vt.name()),
                        None,
                    );
                }
                Ty::Unit
            }
            "copy_from" => {
                if args.len() != 1 {
                    self.err("E0201", span, "`copy_from` takes exactly 1 argument", None);
                    return Ty::Unit;
                }
                let at = self.check_expr(&args[0]);
                let want = vec_of(elem.clone());
                if at != want && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`copy_from` expects {}, found {}", want.name(), at.name()),
                        None,
                    );
                }
                Ty::Unit
            }
            "push" => {
                // In-place mutation through the vec slot (pointer model);
                // returns Unit, so `v.push(x);` is a complete statement.
                if args.len() != 1 {
                    self.err("E0201", span, "`push` takes exactly 1 argument", None);
                    return Ty::Error;
                }
                // Constructors (`None`, `Missing`) check against the
                // element type, like annotated call arguments.
                let at = match self.ctor_use(&args[0]) {
                    Some((cn, cargs)) => {
                        self.check_ctor_call(args[0].id, args[0].span, &cn, &cargs, Some(elem))
                    }
                    None => {
                        let saved = self.expected.clone();
                        self.expected = Some(elem.clone());
                        let t = self.check_expr(&args[0]);
                        self.expected = saved;
                        t
                    }
                };
                if at != *elem && !ty_has_error(&at) && !ty_has_error(elem) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`push` expects {}, found {}", elem.name(), at.name()),
                        None,
                    );
                }
                Ty::Unit
            }
            "pop" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`pop` takes no arguments", None);
                }
                let key = Self::inst_key("Option", std::slice::from_ref(elem));
                self.generic_insts
                    .insert(key, ("Option".to_string(), vec![elem.clone()]));
                opt_of(elem.clone())
            }
            "get" => {
                if args.len() != 1 {
                    self.err("E0201", span, "`get` takes exactly 1 argument", None);
                    return opt_of(elem.clone());
                }
                let at = self.check_expr(&args[0]);
                if !matches!(at, Ty::Int32 | Ty::Int64) && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`get` index must be Int32/Int64, found {}", at.name()),
                        None,
                    );
                }
                let key = Self::inst_key("Option", std::slice::from_ref(elem));
                self.generic_insts
                    .insert(key, ("Option".to_string(), vec![elem.clone()]));
                opt_of(elem.clone())
            }
            "clone" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`clone` takes no arguments", None);
                }
                self.record_vec_inst(elem);
                vec_of(elem.clone())
            }
            "cast" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`cast` takes no arguments", None);
                }
                match self.expected.clone() {
                    Some(Ty::Generic { base, args }) if base == "Vec" && args.len() == 1 => {
                        let key = Self::inst_key("Vec", std::slice::from_ref(&args[0]));
                        self.generic_insts
                            .insert(key, ("Vec".to_string(), vec![args[0].clone()]));
                        vec_of(args[0].clone())
                    }
                    _ => {
                        self.err(
                            "E0201",
                            span,
                            "`cast` target comes from the annotation; annotate the binding",
                            Some("e.g. `val f: Vec<Float64> = ints.cast()`".into()),
                        );
                        Ty::Error
                    }
                }
            }
            "add_scalar" => {
                if !num {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "`add_scalar` needs a numeric `Vec`, found Vec<{}>",
                            elem.name()
                        ),
                        None,
                    );
                    return vec_of(elem.clone());
                }
                if args.len() != 1 {
                    self.err("E0201", span, "`add_scalar` takes exactly 1 argument", None);
                    return vec_of(elem.clone());
                }
                let at = self.check_expr(&args[0]);
                if at != *elem && !ty_has_error(&at) && !ty_has_error(elem) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`add_scalar` expects {}, found {}", elem.name(), at.name()),
                        None,
                    );
                }
                self.record_vec_inst(elem);
                vec_of(elem.clone())
            }
            "add" | "mul" => {
                if !num {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "`{}` needs a numeric `Vec`, found Vec<{}>",
                            method,
                            elem.name()
                        ),
                        None,
                    );
                    return vec_of(elem.clone());
                }
                if args.len() != 1 {
                    self.err(
                        "E0201",
                        span,
                        format!("`{}` takes exactly 1 argument", method),
                        None,
                    );
                    return res_of(vec_of(elem.clone()));
                }
                let at = self.check_expr(&args[0]);
                let want = vec_of(elem.clone());
                if at != want && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`{}` expects {}, found {}", method, want.name(), at.name()),
                        None,
                    );
                }
                self.record_vec_inst(elem);
                res_of(vec_of(elem.clone()))
            }
            "dot" => {
                if *elem != Ty::Float64 && !ty_has_error(elem) {
                    self.err(
                        "E0201",
                        span,
                        format!("`dot` needs `Vec<Float64>`, found Vec<{}>", elem.name()),
                        None,
                    );
                    return Ty::Float64;
                }
                if args.len() != 1 {
                    self.err("E0201", span, "`dot` takes exactly 1 argument", None);
                    return res_of(Ty::Float64);
                }
                let at = self.check_expr(&args[0]);
                let want = vec_of(Ty::Float64);
                if at != want && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`dot` expects {}, found {}", want.name(), at.name()),
                        None,
                    );
                }
                res_of(Ty::Float64)
            }
            "shuffle" => {
                // In-place Fisher-Yates over any element type; the Rng
                // advances through the receiver pointer model.
                if args.len() != 1 {
                    self.err("E0201", span, "`shuffle` takes exactly 1 argument", None);
                    return Ty::Error;
                }
                let at = self.check_expr(&args[0]);
                let want = Ty::Generic {
                    base: "Rng".to_string(),
                    args: vec![],
                };
                if at != want && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`shuffle` expects Rng, found {}", at.name()),
                        None,
                    );
                }
                Ty::Unit
            }
            "sample" => {
                // Random subset without replacement; `n` clamps to length.
                if args.len() != 2 {
                    self.err("E0201", span, "`sample` takes exactly 2 arguments", None);
                    return vec_of(elem.clone());
                }
                let nt = self.check_expr(&args[0]);
                if nt != Ty::Int64 && nt != Ty::Int32 && !ty_has_error(&nt) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`sample` expects an integer count, found {}", nt.name()),
                        None,
                    );
                }
                let at = self.check_expr(&args[1]);
                let want = Ty::Generic {
                    base: "Rng".to_string(),
                    args: vec![],
                };
                if at != want && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[1].span,
                        format!("`sample` expects Rng, found {}", at.name()),
                        None,
                    );
                }
                let t = vec_of(elem.clone());
                self.record_vec_inst(elem);
                t
            }
            "sort" => {
                // In-place stable sort (bottom-up mergesort, NaN sorts
                // last); numeric, Bool, and String elements only.
                if !args.is_empty() {
                    self.err("E0201", span, "`sort` takes no arguments", None);
                }
                match elem {
                    Ty::Int32 | Ty::Int64 | Ty::Float64 | Ty::Bool | Ty::Str => Ty::Unit,
                    other => {
                        if !ty_has_error(other) {
                            self.err(
                                "E0201",
                                span,
                                format!("`sort` needs Int32/Int64/Float64/Bool/String elements, found Vec<{}>", other.name()),
                                None,
                            );
                        }
                        Ty::Unit
                    }
                }
            }
            "order" => {
                // Permutation indices such that `v[order[i]]` is sorted;
                // ties keep original order (stable). Same element gate.
                if !args.is_empty() {
                    self.err("E0201", span, "`order` takes no arguments", None);
                }
                match elem {
                    Ty::Int32 | Ty::Int64 | Ty::Float64 | Ty::Bool | Ty::Str => {
                        self.record_vec_inst(&Ty::Int64);
                        vec_of(Ty::Int64)
                    }
                    other => {
                        if !ty_has_error(other) {
                            self.err(
                                "E0201",
                                span,
                                format!("`order` needs Int32/Int64/Float64/Bool/String elements, found Vec<{}>", other.name()),
                                None,
                            );
                        }
                        vec_of(Ty::Int64)
                    }
                }
            }
            "slice" => {
                // `v[lo:hi]` desugars here: half-open owned copy over any
                // element type; out-of-range bounds trap like indexing.
                if args.len() != 2 {
                    self.err(
                        "E0201",
                        span,
                        format!("`slice` takes exactly 2 arguments, found {}", args.len()),
                        None,
                    );
                    return vec_of(elem.clone());
                }
                for a in args {
                    let at = self.check_expr(a);
                    if at != Ty::Int64 && at != Ty::Int32 && !ty_has_error(&at) {
                        self.err(
                            "E0201",
                            a.span,
                            format!("`slice` expects Int bounds, found {}", at.name()),
                            None,
                        );
                    }
                }
                let t = vec_of(elem.clone());
                self.record_vec_inst(elem);
                t
            }
            "reverse_inplace" => {
                // In-place reversal over any element type (pointer model,
                // like `sort`); returns Unit so the binding stays usable.
                if !args.is_empty() {
                    self.err("E0201", span, "`reverse_inplace` takes no arguments", None);
                }
                Ty::Unit
            }
            "filter_inplace" => {
                // In-place retention over a named Bool predicate (same
                // named-fn rule as `filter`); returns Unit.
                if args.len() != 1 {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "`filter_inplace` takes exactly 1 argument, found {}",
                            args.len()
                        ),
                        None,
                    );
                    return Ty::Unit;
                }
                let Some((ps, r)) =
                    self.fun_value_sig(&args[0], "filter_inplace", 1, std::slice::from_ref(elem))
                else {
                    return Ty::Error;
                };
                if ps.iter().any(ty_has_error) || ty_has_error(&r) {
                    return Ty::Error;
                }
                if ps.len() != 1 || ps[0] != *elem || r != Ty::Bool {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!(
                            "`filter_inplace` needs a 1-argument Bool function over {}, found ({}) -> {}",
                            elem.name(),
                            ps.iter().map(|t| t.name()).collect::<Vec<_>>().join(", "),
                            r.name()
                        ),
                        None,
                    );
                    return Ty::Error;
                }
                self.record_fun_kernel("filter_inplace", vec![elem.clone()]);
                Ty::Unit
            }
            "map_inplace" => {
                // Endofunction method: `f: T -> T` applied through the
                // receiver pointer (like `sort`); returns Unit.
                if args.len() != 1 {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "`map_inplace` takes exactly 1 argument, found {}",
                            args.len()
                        ),
                        None,
                    );
                    return Ty::Unit;
                }
                let Some((ps, r)) =
                    self.fun_value_sig(&args[0], "map_inplace", 1, std::slice::from_ref(elem))
                else {
                    return Ty::Error;
                };
                if ps.iter().any(ty_has_error) || ty_has_error(&r) {
                    return Ty::Error;
                }
                if ps.len() != 1 || ps[0] != *elem || r != *elem {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!(
                            "`map_inplace` function must take and return {} (found ({}) -> {})",
                            elem.name(),
                            ps.iter().map(|t| t.name()).collect::<Vec<_>>().join(", "),
                            r.name()
                        ),
                        None,
                    );
                    return Ty::Error;
                }
                self.record_fun_kernel("map_inplace", vec![elem.clone()]);
                Ty::Unit
            }
            "swap" => {
                // `v.swap(i, j)` - bounds-checked, no aliasing.
                if args.len() != 2 {
                    self.err("E0201", span, "`swap` takes exactly 2 arguments", None);
                    return Ty::Unit;
                }
                self.check_int_arg(&args[0], "swap");
                self.check_int_arg(&args[1], "swap");
                Ty::Unit
            }
            "map2_inplace" => {
                // Phase 9: `v.map2_inplace(f)` - transform each element in
                // place with a named `T -> T`; disjoint (no aliasing).
                if args.len() != 1 {
                    self.err("E0201", span, "`map2_inplace` takes exactly 1 argument", None);
                    return Ty::Unit;
                }
                let Some((ps, r)) =
                    self.fun_value_sig(&args[0], "map2_inplace", 1, std::slice::from_ref(elem))
                else {
                    return Ty::Error;
                };
                if ps.iter().any(ty_has_error) || ty_has_error(&r) {
                    return Ty::Error;
                }
                if ps.len() != 1 || ps[0] != *elem || r != *elem {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!(
                            "`map2_inplace` needs a 1-argument {} -> {} function, found ({}) -> {}",
                            elem.name(),
                            elem.name(),
                            ps.iter().map(|t| t.name()).collect::<Vec<_>>().join(", "),
                            r.name()
                        ),
                        None,
                    );
                    return Ty::Error;
                }
                self.record_fun_kernel("map_inplace", vec![elem.clone()]);
                Ty::Unit
            }
            "set2" => {
                // `v.set2(i, j, a, b)` - write two slots; Copy elements only
                // (owned elements would need two independent moves).
                if args.len() != 4 {
                    self.err("E0201", span, "`set2` takes exactly 4 arguments", None);
                    return Ty::Unit;
                }
                self.check_int_arg(&args[0], "set2");
                self.check_int_arg(&args[1], "set2");
                if !is_copy_ty(elem, &self.structs, &self.enums, &self.hooked) {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "`set2` requires a copyable element type, found Vec<{}>",
                            elem.name()
                        ),
                        Some("use `swap` or `insert` for owned elements".into()),
                    );
                } else {
                    self.check_elem_arg(&args[2], elem, "set2");
                    self.check_elem_arg(&args[3], elem, "set2");
                }
                Ty::Unit
            }
            "get2" => {
                // `v.get2(i, j) -> Option<Vec<T>>` - two owned copies.
                if args.len() != 2 {
                    self.err("E0201", span, "`get2` takes exactly 2 arguments", None);
                    return opt_of(vec_of(elem.clone()));
                }
                self.check_int_arg(&args[0], "get2");
                self.check_int_arg(&args[1], "get2");
                let t = opt_of(vec_of(elem.clone()));
                self.record_ty(&t);
                t
            }
            "extend_from_slice" => {
                // `v.extend_from_slice(&other)` - clone/copy each element.
                if args.len() != 1 {
                    self.err(
                        "E0201",
                        span,
                        "`extend_from_slice` takes exactly 1 argument",
                        None,
                    );
                    return Ty::Unit;
                }
                let at = self.check_expr(&args[0]);
                let inner = Box::new(vec_of(elem.clone()));
                let ok = matches!(&at, Ty::Reference { inner: i, .. } if **i == *inner);
                if !ok && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!(
                            "`extend_from_slice` expects &Vec<{}>, found {}",
                            elem.name(),
                            at.name()
                        ),
                        Some("pass `&other`".into()),
                    );
                }
                Ty::Unit
            }
            "to_bytes_le" => {
                // Phase 4.3: numeric vectors -> owned little-endian `Bytes`.
                if !matches!(elem, Ty::Int32 | Ty::Int64 | Ty::Float64) {
                    self.err(
                        "E0201",
                        span,
                        format!("`to_bytes_le` needs a numeric element type, found Vec<{}>", elem.name()),
                        None,
                    );
                    return Ty::Error;
                }
                if !args.is_empty() {
                    self.err("E0201", span, "`to_bytes_le` takes no arguments", None);
                }
                Ty::Generic { base: "Bytes".to_string(), args: vec![] }
            }
            "from_bytes_le" => {
                // Phase 4.3: `Bytes` -> `Result<Vec<T>, String>` (length must be
                // a multiple of the element width).
                if !matches!(elem, Ty::Int32 | Ty::Int64 | Ty::Float64) {
                    self.err(
                        "E0201",
                        span,
                        format!("`from_bytes_le` needs a numeric element type, found Vec<{}>", elem.name()),
                        None,
                    );
                    return Ty::Error;
                }
                if args.len() != 1 {
                    self.err("E0201", span, "`from_bytes_le` takes exactly 1 argument", None);
                } else {
                    let at = self.check_expr(&args[0]);
                    let bytes_ty = Ty::Generic { base: "Bytes".to_string(), args: vec![] };
                    let ok = matches!(&at, Ty::Reference { inner, .. } if **inner == bytes_ty)
                        || at == bytes_ty;
                    if !ok && !ty_has_error(&at) {
                        self.err(
                            "E0201",
                            args[0].span,
                            format!("`from_bytes_le` expects &Bytes, found {}", at.name()),
                            Some("pass `&b`".into()),
                        );
                    }
                }
                let t = Ty::Generic {
                    base: "Result".to_string(),
                    args: vec![vec_of(elem.clone()), Ty::Str],
                };
                self.record_ty(&t);
                t
            }
            "truncate" => {
                if args.len() != 1 {
                    self.err("E0201", span, "`truncate` takes exactly 1 argument", None);
                    return Ty::Unit;
                }
                self.check_int_arg(&args[0], "truncate");
                Ty::Unit
            }
            "clear" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`clear` takes no arguments", None);
                }
                Ty::Unit
            }
            "insert" => {
                if args.len() != 2 {
                    self.err("E0201", span, "`insert` takes exactly 2 arguments", None);
                    return Ty::Unit;
                }
                self.check_int_arg(&args[0], "insert");
                self.check_elem_arg(&args[1], elem, "insert");
                Ty::Unit
            }
            "remove" | "swap_remove" => {
                if args.len() != 1 {
                    self.err(
                        "E0201",
                        span,
                        format!("`{}` takes exactly 1 argument", method),
                        None,
                    );
                    return elem.clone();
                }
                self.check_int_arg(&args[0], method);
                elem.clone()
            }
            "indices" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`indices` takes no arguments", None);
                }
                self.record_vec_inst(&Ty::Int64);
                vec_of(Ty::Int64)
            }
            "chunks" | "windows" => {
                if args.len() != 1 {
                    self.err(
                        "E0201",
                        span,
                        format!("`{}` takes exactly 1 argument", method),
                        None,
                    );
                    return vec_of(vec_of(elem.clone()));
                }
                self.check_int_arg(&args[0], method);
                let t = vec_of(vec_of(elem.clone()));
                self.record_ty(&t);
                t
            }
            "binary_search" => {
                if args.len() != 1 {
                    self.err(
                        "E0201",
                        span,
                        "`binary_search` takes exactly 1 argument",
                        None,
                    );
                    return opt_of(Ty::Int64);
                }
                self.check_elem_arg(&args[0], elem, "binary_search");
                match elem {
                    Ty::Int32 | Ty::Int64 | Ty::Float64 | Ty::Bool | Ty::Str => {}
                    other => {
                        if !ty_has_error(other) {
                            self.err(
                                "E0201",
                                span,
                                format!(
                                    "`binary_search` needs Int32/Int64/Float64/Bool/String elements, found Vec<{}>",
                                    other.name()
                                ),
                                None,
                            );
                        }
                    }
                }
                let t = opt_of(Ty::Int64);
                self.record_ty(&t);
                t
            }
            "retain" => {
                // Same compaction kernel as `filter_inplace`; the predicate
                // is a named Bool function (closures are deferred).
                if args.len() != 1 {
                    self.err("E0201", span, "`retain` takes exactly 1 argument", None);
                    return Ty::Unit;
                }
                let Some((ps, r)) =
                    self.fun_value_sig(&args[0], "retain", 1, std::slice::from_ref(elem))
                else {
                    return Ty::Error;
                };
                if ps.iter().any(ty_has_error) || ty_has_error(&r) {
                    return Ty::Error;
                }
                if ps.len() != 1 || ps[0] != *elem || r != Ty::Bool {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!(
                            "`retain` needs a 1-argument Bool function over {}, found ({}) -> {}",
                            elem.name(),
                            ps.iter().map(|t| t.name()).collect::<Vec<_>>().join(", "),
                            r.name()
                        ),
                        None,
                    );
                    return Ty::Error;
                }
                self.record_fun_kernel("filter_inplace", vec![elem.clone()]);
                Ty::Unit
            }
            _ => {
                self.err(
                    "E0401",
                    method_span,
                    format!("unknown method `{}` (available on Vec: len, capacity, reserve, resize, fill, copy_from, push, pop, get, get2, set2, swap, map2_inplace, clone, cast, add_scalar, add, mul, dot, shuffle, sample, sort, order, slice, reverse_inplace, filter_inplace, map_inplace, extend_from_slice, truncate, clear, insert, remove, swap_remove, indices, chunks, windows, binary_search, retain)", method),
                    Some("map/filter/mask take closures or slices (deferred)".into()),
                );
                Ty::Error
            }
        }
    }

    /// Array methods, shared by `ArrayD<T>` and `Array<T, N>`. Receiver
    /// borrows; shape queries return owned `Vec<Int64>` snapshots, and
    /// `to_vec` clones the row-major element buffer so the array stays
    /// intact.
    fn check_arrayd_method(
        &mut self,
        span: Span,
        base: &str,
        elem: &Ty,
        method: &str,
        method_span: Span,
        args: &[Expr],
    ) -> Ty {
        let vec_of = |t: Ty| Ty::Generic {
            base: "Vec".to_string(),
            args: vec![t],
        };
        let array_of = |t: Ty| Ty::Generic {
            base: base.to_string(),
            args: vec![t],
        };
        match method {
            "rank" | "len" => {
                if !args.is_empty() {
                    self.err(
                        "E0201",
                        span,
                        format!("`{}` takes no arguments", method),
                        None,
                    );
                }
                Ty::Int64
            }
            "dim" => {
                if args.len() != 1 {
                    self.err(
                        "E0201",
                        span,
                        format!("`dim` takes exactly 1 argument, found {}", args.len()),
                        None,
                    );
                    return Ty::Int64;
                }
                let saved = self.expected.take();
                let at = self.check_expr(&args[0]);
                self.expected = saved;
                if !matches!(at, Ty::Int32 | Ty::Int64) && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`dim` expects an integer axis, found {}", at.name()),
                        None,
                    );
                }
                Ty::Int64
            }
            "shape" | "strides" => {
                if !args.is_empty() {
                    self.err(
                        "E0201",
                        span,
                        format!("`{}` takes no arguments", method),
                        None,
                    );
                }
                self.record_vec_inst(&Ty::Int64);
                vec_of(Ty::Int64)
            }
            "to_vec" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`to_vec` takes no arguments", None);
                }
                self.record_vec_inst(elem);
                vec_of(elem.clone())
            }
            "clone" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`clone` takes no arguments", None);
                }
                let t = array_of(elem.clone());
                self.record_ty(&t);
                t
            }
            _ => {
                self.err(
                    "E0401",
                    method_span,
                    format!(
                        "unknown method `{}` (available on arrays: rank, len, dim, shape, strides, to_vec, clone)",
                        method
                    ),
                    None,
                );
                Ty::Error
            }
        }
    }

    /// `Mat` methods (M1): dense Float64 matrices. Receiver borrows;
    /// fallible kernels report `Result<_, ShapeError>` like the numeric
    /// `Vec` kernels. `det` yields NaN on singular input (total, like
    /// float division); `lu_solve`/`inverse` reject it with `Err`.
    fn check_mat_method(
        &mut self,
        span: Span,
        method: &str,
        method_span: Span,
        args: &[Expr],
    ) -> Ty {
        let mat_ty = || Ty::Generic {
            base: "Mat".to_string(),
            args: vec![],
        };
        let shape_err = Ty::Struct("ShapeError".to_string());
        let res_mat = || Ty::Generic {
            base: "Result".to_string(),
            args: vec![mat_ty(), shape_err.clone()],
        };
        match method {
            "rows" | "cols" => {
                if !args.is_empty() {
                    self.err(
                        "E0201",
                        span,
                        format!("`{}` takes no arguments", method),
                        None,
                    );
                }
                Ty::Int64
            }
            "transpose" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`transpose` takes no arguments", None);
                }
                self.record_ty(&mat_ty());
                mat_ty()
            }
            "matmul" => {
                if args.len() != 1 {
                    self.err("E0201", span, "`matmul` takes exactly 1 argument", None);
                    return res_mat();
                }
                let at = self.check_expr(&args[0]);
                if at != mat_ty() && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`matmul` expects Mat, found {}", at.name()),
                        None,
                    );
                }
                res_mat()
            }
            "lu_solve" => {
                if args.len() != 1 {
                    self.err("E0201", span, "`lu_solve` takes exactly 1 argument", None);
                    return Ty::Generic {
                        base: "Result".to_string(),
                        args: vec![
                            Ty::Generic {
                                base: "Vec".to_string(),
                                args: vec![Ty::Float64],
                            },
                            shape_err.clone(),
                        ],
                    };
                }
                let at = self.check_expr(&args[0]);
                let want = Ty::Generic {
                    base: "Vec".to_string(),
                    args: vec![Ty::Float64],
                };
                if at != want && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`lu_solve` expects Vec<Float64>, found {}", at.name()),
                        None,
                    );
                }
                self.record_vec_inst(&Ty::Float64);
                Ty::Generic {
                    base: "Result".to_string(),
                    args: vec![want, shape_err.clone()],
                }
            }
            "mat_vec" => {
                // S1: matrix-vector product (IRLS needs `X'Wz` without
                // forming diagonals; `m.cols == v.len` else `Err`).
                if args.len() != 1 {
                    self.err("E0201", span, "`mat_vec` takes exactly 1 argument", None);
                    return Ty::Generic {
                        base: "Result".to_string(),
                        args: vec![
                            Ty::Generic {
                                base: "Vec".to_string(),
                                args: vec![Ty::Float64],
                            },
                            shape_err.clone(),
                        ],
                    };
                }
                let at = self.check_expr(&args[0]);
                let want = Ty::Generic {
                    base: "Vec".to_string(),
                    args: vec![Ty::Float64],
                };
                if at != want && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`mat_vec` expects Vec<Float64>, found {}", at.name()),
                        None,
                    );
                }
                self.record_vec_inst(&Ty::Float64);
                Ty::Generic {
                    base: "Result".to_string(),
                    args: vec![want, shape_err.clone()],
                }
            }
            "mat_scale_rows" => {
                // S1: scale each row `i` by `w[i]` (weighted design rows;
                // `m.rows == w.len` else `Err`).
                if args.len() != 1 {
                    self.err(
                        "E0201",
                        span,
                        "`mat_scale_rows` takes exactly 1 argument",
                        None,
                    );
                    return res_mat();
                }
                let at = self.check_expr(&args[0]);
                let want = Ty::Generic {
                    base: "Vec".to_string(),
                    args: vec![Ty::Float64],
                };
                if at != want && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`mat_scale_rows` expects Vec<Float64>, found {}", at.name()),
                        None,
                    );
                }
                self.record_vec_inst(&Ty::Float64);
                res_mat()
            }
            "mat_diag" => {
                // S1: main diagonal as a vector (always total: length is
                // `min(rows, cols)`, so covariance diagonals read cleanly).
                if !args.is_empty() {
                    self.err("E0201", span, "`mat_diag` takes no arguments", None);
                }
                self.record_vec_inst(&Ty::Float64);
                Ty::Generic {
                    base: "Vec".to_string(),
                    args: vec![Ty::Float64],
                }
            }
            "mat_col" => {
                // Column as a vector (traps out of bounds, like indexing).
                if args.len() != 1 {
                    self.err("E0201", span, "`mat_col` takes exactly 1 argument", None);
                    return Ty::Error;
                }
                let at = self.check_expr(&args[0]);
                if at != Ty::Int64 && at != Ty::Int32 && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`mat_col` expects an Int column, found {}", at.name()),
                        None,
                    );
                }
                self.record_vec_inst(&Ty::Float64);
                Ty::Generic {
                    base: "Vec".to_string(),
                    args: vec![Ty::Float64],
                }
            }
            "det" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`det` takes no arguments", None);
                }
                Ty::Float64
            }
            "inverse" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`inverse` takes no arguments", None);
                }
                res_mat()
            }
            "cholesky" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`cholesky` takes no arguments", None);
                }
                res_mat()
            }
            // Symmetric Jacobi eigen decomposition (values descending, R
            // convention) and one-sided Jacobi SVD (needs rows >= cols).
            // Each is self-contained (recomputed per accessor, documented).
            "eigen_values" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`eigen_values` takes no arguments", None);
                }
                self.record_vec_inst(&Ty::Float64);
                Ty::Generic {
                    base: "Result".to_string(),
                    args: vec![
                        Ty::Generic {
                            base: "Vec".to_string(),
                            args: vec![Ty::Float64],
                        },
                        shape_err.clone(),
                    ],
                }
            }
            "eigen_vectors" | "svd_u" | "svd_vt" => {
                if !args.is_empty() {
                    self.err(
                        "E0201",
                        span,
                        format!("`{}` takes no arguments", method),
                        None,
                    );
                }
                // SVD internals stage through Vec<Float64> buffers.
                self.record_vec_inst(&Ty::Float64);
                res_mat()
            }
            "svd_s" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`svd_s` takes no arguments", None);
                }
                self.record_vec_inst(&Ty::Float64);
                Ty::Generic {
                    base: "Result".to_string(),
                    args: vec![
                        Ty::Generic {
                            base: "Vec".to_string(),
                            args: vec![Ty::Float64],
                        },
                        shape_err.clone(),
                    ],
                }
            }
            "clone" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`clone` takes no arguments", None);
                }
                self.record_ty(&mat_ty());
                mat_ty()
            }
            _ => {
                self.err(
                    "E0401",
                    method_span,
                    format!("unknown method `{}` (available on Mat: rows, cols, transpose, matmul, mat_vec, mat_scale_rows, mat_diag, mat_col, eigen_values, eigen_vectors, svd_u, svd_s, svd_vt, lu_solve, det, inverse, cholesky, clone)", method),
                    None,
                );
                Ty::Error
            }
        }
    }

    /// Resolve a Stage-1 function operand to (param types, return type).
    /// Only bare `fun` items qualify (never `main`, methods, or builtins).
    fn fun_value_sig(
        &mut self,
        arg: &Expr,
        what: &str,
        arity: usize,
        score: &[Ty],
    ) -> Option<(Vec<Ty>, Ty)> {
        let fname = match &arg.kind {
            ExprKind::Var(n) => n.clone(),
            _ => {
                self.err(
                    "E0401",
                    arg.span,
                    format!(
                        "`{}` needs a named function (e.g. `{}(v, double_it)`); closures and call expressions are deferred",
                        what, what
                    ),
                    None,
                );
                return None;
            }
        };
        if fname == "main" {
            self.err(
                "E0401",
                arg.span,
                format!("`{}` cannot take `main` as a function", what),
                None,
            );
            return None;
        }
        let cands = self.resolve_all(&fname, arity);
        let id = match cands.len() {
            0 => None,
            1 => Some(cands[0]),
            _ => {
                let table: Vec<(crate::ast::NodeId, Vec<Ty>)> = cands
                    .iter()
                    .filter_map(|fid| self.sigs.get(fid).map(|(p, _)| (*fid, p.clone())))
                    .collect();
                match Self::pick_overload(&table, score) {
                    Some(id) => Some(id),
                    None => {
                        self.err(
                            "E0201",
                            arg.span,
                            format!(
                                "`{}`: ambiguous overload of `{}`; annotate the call",
                                what, fname
                            ),
                            None,
                        );
                        return None;
                    }
                }
            }
        };
        let id = match id {
            Some(id) => id,
            None => {
                let known = self.fun_arities(&fname);
                if known.is_empty() {
                    self.err(
                        "E0401",
                        arg.span,
                        format!("`{}`: unknown function `{}`", what, fname),
                        Some("pass a `fun` item defined with `fun`".into()),
                    );
                } else {
                    self.err(
                        "E0201",
                        arg.span,
                        format!(
                            "`{}` needs a {}-argument function, `{}` takes {}",
                            what,
                            arity,
                            fname,
                            known
                                .iter()
                                .map(|a| a.to_string())
                                .collect::<Vec<_>>()
                                .join(" or ")
                        ),
                        Some("define a matching overload".into()),
                    );
                }
                return None;
            }
        };
        self.sigs.get(&id).cloned()
    }

    /// Record one functional C kernel instantiation (deduped).
    fn record_fun_kernel(&mut self, kind: &str, tys: Vec<Ty>) {
        let entry = (kind.to_string(), tys);
        if !self.fun_kernels.contains(&entry) {
            self.fun_kernels.push(entry);
        }
    }

    /// C1 Stage-1 functionals over named functions. The function argument
    /// must be a bare `fun` item (no closures, no methods, no builtins);
    /// its signature is checked structurally against the element types.
    /// Records the C kernel instantiation for codegen.
    fn check_functional(&mut self, span: Span, name: &str, args: &[Expr]) -> Ty {
        let scalar = |t: &Ty| matches!(t, Ty::Int32 | Ty::Int64 | Ty::Float64 | Ty::Bool | Ty::Str);
        let vec_of = |t: Ty| Ty::Generic {
            base: "Vec".to_string(),
            args: vec![t],
        };
        match name {
            "map" => {
                if args.len() != 2 {
                    self.err(
                        "E0201",
                        span,
                        format!("`map` takes exactly 2 arguments, found {}", args.len()),
                        None,
                    );
                    return Ty::Error;
                }
                let vt = self.check_expr(&args[0]);
                if ty_has_error(&vt) {
                    return Ty::Error;
                }
                let t = match vt {
                    Ty::Generic { base, args } if base == "Vec" && args.len() == 1 => {
                        args[0].clone()
                    }
                    _ => {
                        self.err(
                            "E0201",
                            args[0].span,
                            format!("`map` expects Vec<T> first, found {}", vt.name()),
                            None,
                        );
                        return Ty::Error;
                    }
                };
                if !scalar(&t) && !ty_has_error(&t) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!(
                            "`map` supports Int32/Int64/Float64/Bool/String elements, found {}",
                            t.name()
                        ),
                        None,
                    );
                    return Ty::Error;
                }
                let Some((ps, r)) =
                    self.fun_value_sig(&args[1], "map", 1, std::slice::from_ref(&t))
                else {
                    return Ty::Error;
                };
                if ps.iter().any(ty_has_error) || ty_has_error(&r) {
                    return Ty::Error;
                }
                if (ps.len() != 1 || ps[0] != t) && !ty_has_error(&t) {
                    self.err(
                        "E0201",
                        args[1].span,
                        format!(
                            "`map` function must take exactly one {} (found {})",
                            t.name(),
                            if ps.is_empty() {
                                "no arguments".to_string()
                            } else {
                                ps.iter().map(|p| p.name()).collect::<Vec<_>>().join(", ")
                            }
                        ),
                        None,
                    );
                    return Ty::Error;
                }
                if !scalar(&r) && !ty_has_error(&r) {
                    self.err(
                        "E0201",
                        args[1].span,
                        format!(
                            "`map` function must return a scalar/String (found {})",
                            r.name()
                        ),
                        None,
                    );
                    return Ty::Error;
                }
                self.record_vec_inst(&t);
                self.record_vec_inst(&r);
                let key = vec![t.clone(), r.clone()];
                self.record_fun_kernel("map", key);
                vec_of(r)
            }
            "filter" => {
                if args.len() != 2 {
                    self.err(
                        "E0201",
                        span,
                        format!("`filter` takes exactly 2 arguments, found {}", args.len()),
                        None,
                    );
                    return Ty::Error;
                }
                let vt = self.check_expr(&args[0]);
                if ty_has_error(&vt) {
                    return Ty::Error;
                }
                let t = match vt {
                    Ty::Generic { base, args } if base == "Vec" && args.len() == 1 => {
                        args[0].clone()
                    }
                    _ => {
                        self.err(
                            "E0201",
                            args[0].span,
                            format!("`filter` expects Vec<T> first, found {}", vt.name()),
                            None,
                        );
                        return Ty::Error;
                    }
                };
                if !scalar(&t) && !ty_has_error(&t) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!(
                            "`filter` supports Int32/Int64/Float64/Bool/String elements, found {}",
                            t.name()
                        ),
                        None,
                    );
                    return Ty::Error;
                }
                let Some((ps, r)) =
                    self.fun_value_sig(&args[1], "filter", 1, std::slice::from_ref(&t))
                else {
                    return Ty::Error;
                };
                if ps.iter().any(ty_has_error) || ty_has_error(&r) {
                    return Ty::Error;
                }
                if (ps.len() != 1 || ps[0] != t || r != Ty::Bool) && !ty_has_error(&t) {
                    self.err(
                        "E0201",
                        args[1].span,
                        format!("`filter` predicate must be `({}) -> Bool`", t.name()),
                        None,
                    );
                    return Ty::Error;
                }
                self.record_vec_inst(&t);
                let key = vec![t.clone()];
                self.record_fun_kernel("filter", key);
                vec_of(t)
            }
            "fold" => {
                if args.len() != 3 {
                    self.err(
                        "E0201",
                        span,
                        format!("`fold` takes exactly 3 arguments, found {}", args.len()),
                        None,
                    );
                    return Ty::Error;
                }
                let vt = self.check_expr(&args[0]);
                if ty_has_error(&vt) {
                    return Ty::Error;
                }
                let t = match vt {
                    Ty::Generic { base, args } if base == "Vec" && args.len() == 1 => {
                        args[0].clone()
                    }
                    _ => {
                        self.err(
                            "E0201",
                            args[0].span,
                            format!("`fold` expects Vec<T> first, found {}", vt.name()),
                            None,
                        );
                        return Ty::Error;
                    }
                };
                if !scalar(&t) && !ty_has_error(&t) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!(
                            "`fold` supports Int32/Int64/Float64/Bool/String elements, found {}",
                            t.name()
                        ),
                        None,
                    );
                    return Ty::Error;
                }
                let a = self.check_expr(&args[1]);
                if ty_has_error(&a) {
                    return Ty::Error;
                }
                if !scalar(&a) && !ty_has_error(&a) {
                    self.err(
                        "E0201",
                        args[1].span,
                        format!(
                            "`fold` accumulator must be a scalar/String (found {})",
                            a.name()
                        ),
                        None,
                    );
                    return Ty::Error;
                }
                let Some((ps, r)) =
                    self.fun_value_sig(&args[2], "fold", 2, &[a.clone(), t.clone()])
                else {
                    return Ty::Error;
                };
                if ps.iter().any(ty_has_error) || ty_has_error(&r) {
                    return Ty::Error;
                }
                if (ps.len() != 2 || ps[0] != a || ps[1] != t || r != a)
                    && !ty_has_error(&t)
                    && !ty_has_error(&a)
                {
                    self.err(
                        "E0201",
                        args[2].span,
                        format!(
                            "`fold` function must be `({}, {}) -> {}`",
                            a.name(),
                            t.name(),
                            a.name()
                        ),
                        None,
                    );
                    return Ty::Error;
                }
                self.record_vec_inst(&t);
                self.record_vec_inst(&a);
                let key = vec![a.clone(), t.clone()];
                self.record_fun_kernel("fold", key);
                a
            }
            "split_apply" => {
                // Honest tapply core: per-level Float64 groups through a
                // named `(Vec<Float64>) -> Float64` combine (level order).
                if args.len() != 3 {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "`split_apply` takes exactly 3 arguments, found {}",
                            args.len()
                        ),
                        None,
                    );
                    return Ty::Error;
                }
                let ft = self.check_expr(&args[0]);
                if ty_has_error(&ft) {
                    return Ty::Error;
                }
                if !matches!(&ft, Ty::Generic { base, args } if base == "Factor" && args.is_empty())
                {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`split_apply` expects Factor first, found {}", ft.name()),
                        None,
                    );
                    return Ty::Error;
                }
                let vt = self.check_expr(&args[1]);
                let want = vec_of(Ty::Float64);
                if vt != want && !ty_has_error(&vt) {
                    self.err(
                        "E0201",
                        args[1].span,
                        format!(
                            "`split_apply` expects Vec<Float64> second, found {}",
                            vt.name()
                        ),
                        None,
                    );
                    return Ty::Error;
                }
                let Some((ps, r)) =
                    self.fun_value_sig(&args[2], "split_apply", 1, std::slice::from_ref(&vt))
                else {
                    return Ty::Error;
                };
                if ps.iter().any(ty_has_error) || ty_has_error(&r) {
                    return Ty::Error;
                }
                if ps.len() != 1 || ps[0] != want || r != Ty::Float64 {
                    self.err(
                        "E0201",
                        args[2].span,
                        "`split_apply` combine must be `(Vec<Float64>) -> Float64`".to_string(),
                        None,
                    );
                    return Ty::Error;
                }
                self.record_vec_inst(&Ty::Float64);
                self.record_ty(&ft);
                self.record_fun_kernel("split_apply", vec![]);
                want
            }
            "process_blocks" => {
                // Block-wise named `(Vec<Float64>) -> Vec<Float64>`
                // transform (audio-style block processing without closures).
                if args.len() != 3 {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "`process_blocks` takes exactly 3 arguments, found {}",
                            args.len()
                        ),
                        None,
                    );
                    return Ty::Error;
                }
                let vt = self.check_expr(&args[0]);
                let want = vec_of(Ty::Float64);
                if vt != want && !ty_has_error(&vt) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!(
                            "`process_blocks` expects Vec<Float64> first, found {}",
                            vt.name()
                        ),
                        None,
                    );
                    return Ty::Error;
                }
                let bt = self.check_expr(&args[1]);
                if bt != Ty::Int64 && bt != Ty::Int32 && !ty_has_error(&bt) {
                    self.err(
                        "E0201",
                        args[1].span,
                        format!(
                            "`process_blocks` expects Int64 block size second, found {}",
                            bt.name()
                        ),
                        None,
                    );
                    return Ty::Error;
                }
                let Some((ps, r)) =
                    self.fun_value_sig(&args[2], "process_blocks", 1, std::slice::from_ref(&want))
                else {
                    return Ty::Error;
                };
                if ps.iter().any(ty_has_error) || ty_has_error(&r) {
                    return Ty::Error;
                }
                if ps.len() != 1 || ps[0] != want || r != want {
                    self.err(
                        "E0201",
                        args[2].span,
                        "`process_blocks` function must be `(Vec<Float64>) -> Vec<Float64>`".to_string(),
                        None,
                    );
                    return Ty::Error;
                }
                self.record_vec_inst(&Ty::Float64);
                self.record_fun_kernel("process_blocks", vec![]);
                want
            }
            _ => {
                self.err(
                    "E0401",
                    span,
                    format!("unknown functional `{}`", name),
                    None,
                );
                Ty::Error
            }
        }
    }

    /// `Factor` methods (F1): level/code accessors plus the level-algebra
    /// verbs. Code 0 is missing (`""` on construction, `"NA"` in
    /// `as_strings`); all verbs are total and preserve code-0 entries.
    fn check_factor_method(
        &mut self,
        span: Span,
        method: &str,
        method_span: Span,
        args: &[Expr],
    ) -> Ty {
        let fac_ty = || Ty::Generic {
            base: "Factor".to_string(),
            args: vec![],
        };
        let str_vec = || Ty::Generic {
            base: "Vec".to_string(),
            args: vec![Ty::Str],
        };
        let int_vec = || Ty::Generic {
            base: "Vec".to_string(),
            args: vec![Ty::Int32],
        };
        match method {
            "levels" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`levels` takes no arguments", None);
                }
                self.record_vec_inst(&Ty::Str);
                str_vec()
            }
            "codes" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`codes` takes no arguments", None);
                }
                self.record_vec_inst(&Ty::Int32);
                int_vec()
            }
            "as_strings" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`as_strings` takes no arguments", None);
                }
                self.record_vec_inst(&Ty::Str);
                str_vec()
            }
            "relevel" => {
                if args.len() != 1 {
                    self.err("E0201", span, "`relevel` takes exactly 1 argument", None);
                    return fac_ty();
                }
                let at = self.check_expr(&args[0]);
                if at != Ty::Str && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`relevel` expects String, found {}", at.name()),
                        None,
                    );
                }
                fac_ty()
            }
            "reorder_by_count" | "droplevels" | "clone" => {
                if !args.is_empty() {
                    self.err(
                        "E0201",
                        span,
                        format!("`{}` takes no arguments", method),
                        None,
                    );
                }
                fac_ty()
            }
            _ => {
                self.err(
                    "E0401",
                    method_span,
                    format!("unknown method `{}` (available on Factor: levels, codes, as_strings, relevel, reorder_by_count, droplevels, clone)", method),
                    None,
                );
                Ty::Error
            }
        }
    }

    /// `StringIndex` methods: length, membership, lookup, insertion, key
    /// snapshot, and deep clone. Keys are `String` and positions are `Int64`.
    fn check_map_method(&mut self, k: &Ty, v: &Ty, method: &str, method_span: Span, args: &[Expr]) -> Ty {
        let _map_ty = Ty::Generic { base: "Map".to_string(), args: vec![k.clone(), v.clone()] };
        let opt_v = || Ty::Generic { base: "Option".to_string(), args: vec![v.clone()] };
        let vec_k = || Ty::Generic { base: "Vec".to_string(), args: vec![k.clone()] };
        let vec_v = || Ty::Generic { base: "Vec".to_string(), args: vec![v.clone()] };
        let check_key = |this: &mut Self, e: &Expr, name: &str| {
            let saved = this.expected.replace(k.clone());
            let at = this.check_expr(e);
            this.expected = saved;
            if at != *k && !ty_has_error(&at) {
                this.err("E0201", e.span, format!("`{}` expects key {}, found {}", name, k.name(), at.name()), None);
            }
        };
        let check_val = |this: &mut Self, e: &Expr, name: &str| {
            let saved = this.expected.replace(v.clone());
            let at = this.check_expr(e);
            this.expected = saved;
            if at != *v && !ty_has_error(&at) {
                this.err("E0201", e.span, format!("`{}` expects value {}, found {}", name, v.name(), at.name()), None);
            }
        };
        match method {
            "len" => { if !args.is_empty() { self.err("E0201", method_span, "`len` takes no arguments", None); } Ty::Int64 }
            "contains" => {
                if args.len() != 1 { self.err("E0201", method_span, "`contains` takes exactly 1 argument", None); return Ty::Bool; }
                check_key(self, &args[0], "contains"); Ty::Bool
            }
            "get" => {
                if args.len() != 1 { self.err("E0201", method_span, "`get` takes exactly 1 argument", None); let t=opt_v(); self.record_ty(&t); return t; }
                check_key(self, &args[0], "get"); let t=opt_v(); self.record_ty(&t); t
            }
            "get_or_insert" => {
                if args.len() != 2 { self.err("E0201", method_span, "`get_or_insert` takes exactly 2 arguments", None); return v.clone(); }
                check_key(self, &args[0], "get_or_insert"); check_val(self, &args[1], "get_or_insert"); v.clone()
            }
            "insert" => {
                if args.len() != 2 { self.err("E0201", method_span, "`insert` takes exactly 2 arguments", None); let t=opt_v(); self.record_ty(&t); return t; }
                check_key(self, &args[0], "insert"); check_val(self, &args[1], "insert"); let t=opt_v(); self.record_ty(&t); t
            }
            "remove" | "take" => {
                if args.len() != 1 { self.err("E0201", method_span, format!("`{}` takes exactly 1 argument", method), None); let t=opt_v(); self.record_ty(&t); return t; }
                check_key(self, &args[0], method); let t=opt_v(); self.record_ty(&t); t
            }
            "keys" => { if !args.is_empty() { self.err("E0201", method_span, "`keys` takes no arguments", None); } let t=vec_k(); self.record_ty(&t); t }
            "values" => { if !args.is_empty() { self.err("E0201", method_span, "`values` takes no arguments", None); } let t=vec_v(); self.record_ty(&t); t }
            "clear" => { if !args.is_empty() { self.err("E0201", method_span, "`clear` takes no arguments", None); } Ty::Unit }
            "update" => {
                if args.len() != 2 { self.err("E0201", method_span, "`update` takes exactly 2 arguments (key, f)", None); return Ty::Bool; }
                check_key(self, &args[0], "update");
                let Some((ps, r)) = self.fun_value_sig(&args[1], "update", 1, std::slice::from_ref(v)) else {
                    return Ty::Bool;
                };
                if ps.len() != 1 || ps[0] != *v || r != *v {
                    self.err("E0201", args[1].span, format!("`update` needs a 1-argument {} -> {} function", v.name(), v.name()), None);
                }
                Ty::Bool
            }
            _ => {
                self.err("E0401", method_span, format!("unknown method `{}` (available on Map: len, contains, get, get_or_insert, insert, remove, take, keys, values, clear, update)", method), None);
                Ty::Error
            }
        }
    }

    fn check_string_index_method(&mut self, method: &str, method_span: Span, args: &[Expr]) -> Ty {
        let idx_ty = || Ty::Generic {
            base: "StringIndex".to_string(),
            args: vec![],
        };
        let str_vec = || Ty::Generic {
            base: "Vec".to_string(),
            args: vec![Ty::Str],
        };
        let opt_i64 = || Ty::Generic {
            base: "Option".to_string(),
            args: vec![Ty::Int64],
        };
        match method {
            "len" => {
                if !args.is_empty() {
                    self.err("E0201", method_span, "`len` takes no arguments", None);
                }
                Ty::Int64
            }
            "contains" => {
                if args.len() != 1 {
                    self.err(
                        "E0201",
                        method_span,
                        "`contains` takes exactly 1 argument",
                        None,
                    );
                    return Ty::Bool;
                }
                let at = self.check_expr(&args[0]);
                if at != Ty::Str && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`contains` expects a String key, found {}", at.name()),
                        None,
                    );
                }
                Ty::Bool
            }
            "get" => {
                if args.len() != 1 {
                    self.err("E0201", method_span, "`get` takes exactly 1 argument", None);
                    return opt_i64();
                }
                let at = self.check_expr(&args[0]);
                if at != Ty::Str && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`get` expects a String key, found {}", at.name()),
                        None,
                    );
                }
                opt_i64()
            }
            "get_or_insert" => {
                if args.len() != 1 {
                    self.err(
                        "E0201",
                        method_span,
                        "`get_or_insert` takes exactly 1 argument",
                        None,
                    );
                    return Ty::Int64;
                }
                let at = self.check_expr(&args[0]);
                if at != Ty::Str && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`get_or_insert` expects a String key, found {}", at.name()),
                        None,
                    );
                }
                Ty::Int64
            }
            "keys" => {
                if !args.is_empty() {
                    self.err("E0201", method_span, "`keys` takes no arguments", None);
                }
                str_vec()
            }
            "clone" => {
                if !args.is_empty() {
                    self.err("E0201", method_span, "`clone` takes no arguments", None);
                }
                idx_ty()
            }
            _ => {
                self.err(
                    "E0401",
                    method_span,
                    format!(
                        "unknown method `{}` (available on StringIndex: len, contains, get, get_or_insert, keys, clone)",
                        method
                    ),
                    None,
                );
                Ty::Error
            }
        }
    }

    /// `String` methods (J1): splitting, trimming, and total parsing.
    /// Parsing yields `Option` (never traps): `None` on any malformed input.
    fn check_str_method(
        &mut self,
        span: Span,
        method: &str,
        method_span: Span,
        args: &[Expr],
    ) -> Ty {
        let opt_of = |t: Ty| Ty::Generic {
            base: "Option".to_string(),
            args: vec![t],
        };
        match method {
            "split" => {
                if args.len() != 1 {
                    self.err("E0201", span, "`split` takes exactly 1 argument", None);
                    return Ty::Generic {
                        base: "Vec".to_string(),
                        args: vec![Ty::Str],
                    };
                }
                let at = self.check_expr(&args[0]);
                if at != Ty::Str && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`split` expects a String delimiter, found {}", at.name()),
                        None,
                    );
                }
                self.record_vec_inst(&Ty::Str);
                Ty::Generic {
                    base: "Vec".to_string(),
                    args: vec![Ty::Str],
                }
            }
            "trim" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`trim` takes no arguments", None);
                }
                Ty::Str
            }
            "clone" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`clone` takes no arguments", None);
                }
                Ty::Str
            }
            "len" => {
                // F2: byte length (no compiler change beyond this accessor;
                // all string verbs build on len/byte_at/slice in stdlib).
                if !args.is_empty() {
                    self.err("E0201", span, "`len` takes no arguments", None);
                }
                Ty::Int64
            }
            "nchars" => {
                // Unicode scalar count (invalid bytes count as U+FFFD
                // each, matching the decoder below).
                if !args.is_empty() {
                    self.err("E0201", span, "`nchars` takes no arguments", None);
                }
                Ty::Int64
            }
            "to_upper" | "to_lower" => {
                // Unicode-aware case fold (ASCII + Latin-1; other scalars
                // pass through, documented).
                if !args.is_empty() {
                    self.err(
                        "E0201",
                        span,
                        format!("`{}` takes no arguments", method),
                        None,
                    );
                }
                Ty::Str
            }
            "byte_at" => {
                // F2: byte value at a 0-based index (traps out of bounds,
                // exactly like `Vec` indexing).
                if args.len() != 1 {
                    self.err("E0201", span, "`byte_at` takes exactly 1 argument", None);
                    return Ty::Int64;
                }
                let at = self.check_expr(&args[0]);
                if at != Ty::Int64 && at != Ty::Int32 && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`byte_at` expects an Int index, found {}", at.name()),
                        None,
                    );
                }
                Ty::Int64
            }
            "slice" => {
                // F2: `slice(start, end)` byte substring, 0-based half-open
                // (traps on out-of-range bounds, like `byte_at`).
                if args.len() != 2 {
                    self.err("E0201", span, "`slice` takes exactly 2 arguments", None);
                    return Ty::Str;
                }
                for a in args {
                    let at = self.check_expr(a);
                    if at != Ty::Int64 && at != Ty::Int32 && !ty_has_error(&at) {
                        self.err(
                            "E0201",
                            a.span,
                            format!("`slice` expects Int bounds, found {}", at.name()),
                            None,
                        );
                    }
                }
                Ty::Str
            }
            "bytes" => {
                // Phase 4: copy the bytes into an owned `Bytes`.
                if !args.is_empty() {
                    self.err("E0201", span, "`bytes` takes no arguments", None);
                }
                Ty::Generic { base: "Bytes".to_string(), args: vec![] }
            }
            "chars" => {
                // Phase 4 / item 10: Unicode scalar values as `Int64`s.
                if !args.is_empty() {
                    self.err("E0201", span, "`chars` takes no arguments", None);
                }
                let t = Ty::Generic {
                    base: "Vec".to_string(),
                    args: vec![Ty::Int64],
                };
                self.record_ty(&t);
                t
            }
            "char_len" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`char_len` takes no arguments", None);
                }
                Ty::Int64
            }
            "char_slice" => {
                if args.len() != 2 {
                    self.err("E0201", span, "`char_slice` takes exactly 2 arguments", None);
                    return Ty::Str;
                }
                for a in args {
                    let at = self.check_expr(a);
                    if !matches!(at, Ty::Int32 | Ty::Int64) && !ty_has_error(&at) {
                        self.err(
                            "E0201",
                            a.span,
                            format!("`char_slice` expects Int bounds, found {}", at.name()),
                            None,
                        );
                    }
                }
                Ty::Str
            }
            "parse_int" | "parse_float" => {
                if !args.is_empty() {
                    self.err(
                        "E0201",
                        span,
                        format!("`{}` takes no arguments", method),
                        None,
                    );
                }
                let t = if method == "parse_int" {
                    Ty::Int64
                } else {
                    Ty::Float64
                };
                let key = Self::inst_key("Option", std::slice::from_ref(&t));
                self.generic_insts
                    .insert(key, ("Option".to_string(), vec![t.clone()]));
                opt_of(t)
            }
            _ => {
                self.err(
                    "E0401",
                    method_span,
                    format!(
                        "unknown method `{}` (available on String: split, trim, clone, len, nchars, bytes, chars, char_len, char_slice, to_upper, to_lower, byte_at, slice, parse_int, parse_float)",
                        method
                    ),
                    None,
                );
                Ty::Error
            }
        }
    }

    /// J5 `Rng` methods. The generator mutates through the receiver pointer
    /// (same model as `Vec::push`), so calls advance the caller's stream.
    fn check_rng_method(
        &mut self,
        span: Span,
        method: &str,
        method_span: Span,
        args: &[Expr],
    ) -> Ty {
        match method {
            "next_f64" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`next_f64` takes no arguments", None);
                }
                Ty::Float64
            }
            "next_int" => {
                if args.len() != 1 {
                    self.err("E0201", span, "`next_int` takes exactly 1 argument", None);
                    return Ty::Int64;
                }
                let at = self.check_expr(&args[0]);
                if at != Ty::Int64 && at != Ty::Int32 && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        args[0].span,
                        format!("`next_int` expects an integer bound, found {}", at.name()),
                        None,
                    );
                }
                Ty::Int64
            }
            _ => {
                self.err(
                    "E0401",
                    method_span,
                    format!(
                        "unknown method `{}` (available on Rng: next_f64, next_int)",
                        method
                    ),
                    None,
                );
                Ty::Error
            }
        }
    }

    /// J2 file/CSV/JSON builtins (C-backed; row/offset-attributed `String`
    /// errors, so no new error types are needed).
    fn io_result_int(&mut self) -> Ty {
        let t = Ty::Generic {
            base: "Result".to_string(),
            args: vec![Ty::Int64, Ty::Str],
        };
        self.record_ty(&t);
        t
    }

    fn io_result_str(&mut self) -> Ty {
        let t = Ty::Generic {
            base: "Result".to_string(),
            args: vec![Ty::Str, Ty::Str],
        };
        self.record_ty(&t);
        t
    }

    fn check_io_builtin(&mut self, span: Span, name: &str, args: &[Expr]) -> Ty {
        let rows_t = || Ty::Generic {
            base: "Vec".to_string(),
            args: vec![Ty::Generic {
                base: "Vec".to_string(),
                args: vec![Ty::Str],
            }],
        };
        let str_res = || Ty::Generic {
            base: "Result".to_string(),
            args: vec![Ty::Str, Ty::Str],
        };
        let rows_res = || Ty::Generic {
            base: "Result".to_string(),
            args: vec![rows_t(), Ty::Str],
        };
        if (name == "read_file" || name == "read_file_limit") && hermetic() {
            self.err(
                "E0401",
                span,
                format!(
                    "`{}` is denied in hermetic runs (filesystem is an input)",
                    name
                ),
                Some("drop `--hermetic` or pass data through a parameter".into()),
            );
            return str_res();
        }
        let want = match name {
            "read_file" | "csv_bad_rows" | "json_rows" | "bytes_to_string" => 1,
            _ => 2,
        };
        if args.len() != want {
            self.err(
                "E0201",
                span,
                format!(
                    "`{}` takes exactly {} argument(s), found {}",
                    name,
                    want,
                    args.len()
                ),
                None,
            );
            return if name == "csv_bad_rows" {
                Ty::Generic {
                    base: "Vec".to_string(),
                    args: vec![Ty::Int64],
                }
            } else if name == "csv_rows" || name == "json_rows" {
                rows_res()
            } else {
                str_res()
            };
        }
        let expect = |this: &mut Self, i: usize, want: &Ty, what: &str| {
            let at = this.check_expr(&args[i]);
            if *want == Ty::Int64 && at == Ty::Int32 {
                this.types.insert(args[i].id, Ty::Int64);
            } else if &at != want && !ty_has_error(&at) {
                this.err(
                    "E0201",
                    args[i].span,
                    format!(
                        "`{}` expects {} {}, found {}",
                        name,
                        what,
                        want.name(),
                        at.name()
                    ),
                    None,
                );
            }
        };
        self.check_alloc_effect(span, &format!("calling allocating builtin `{}`", name));
        let t = match name {
            "read_file" => {
                expect(self, 0, &Ty::Str, "path");
                str_res()
            }
            "read_file_limit" => {
                expect(self, 0, &Ty::Str, "path");
                expect(self, 1, &Ty::Int64, "max bytes");
                str_res()
            }
            "bytes_to_string" => {
                let vi = Ty::Generic {
                    base: "Vec".to_string(),
                    args: vec![Ty::Int64],
                };
                expect(self, 0, &vi, "Vec<Int64> bytes");
                self.record_ty(&vi);
                str_res()
            }
            "csv_rows" => {
                expect(self, 0, &Ty::Str, "content");
                expect(self, 1, &Ty::Bool, "strict flag");
                rows_res()
            }
            "csv_bad_rows" => {
                expect(self, 0, &Ty::Str, "content");
                Ty::Generic {
                    base: "Vec".to_string(),
                    args: vec![Ty::Int64],
                }
            }
            _ => {
                expect(self, 0, &Ty::Str, "content");
                rows_res()
            }
        };
        self.record_ty(&t);
        t
    }

    /// Whether a value can be `println`-ed: primitives plus `Vec` /
    /// `Option` / `Result` / `Missing` nesting over printable types
    /// (structs, enums, and references stay E0201 until stdlib `Display`
    /// in 0.2.0).
    fn printable(ty: &Ty) -> bool {
        match ty {
            Ty::Int32 | Ty::Int64 | Ty::Float64 | Ty::Bool | Ty::Str => true,
            Ty::Generic { base, args }
                if base == "Vec" || base == "Option" || base == "Missing" =>
            {
                args.len() == 1 && Self::printable(&args[0])
            }
            Ty::Generic { base, args } if base == "Result" => {
                args.len() == 2 && Self::printable(&args[0]) && Self::printable(&args[1])
            }
            Ty::Generic { base, args } if base == "Mat" => args.is_empty(),
            Ty::Generic { base, args } if base == "Factor" => args.is_empty(),
            Ty::Generic { base, args } if bounded_str_cap(base).is_some() => args.is_empty(),
            Ty::Generic { base, args }
                if bounded_vec_cap(base).is_some()
                    || bounded_region_vec_info(base).is_some()
                    || arena_vec_region(base).is_some() =>
            {
                args.len() == 1 && Self::printable(&args[0])
            }
            _ => false,
        }
    }

    /// Record every composite instantiation inside a printed type so codegen
    /// emits `vfmt_`/`vprint_` helpers exactly for these (nested included).
    fn record_print_insts(ty: &Ty, out: &mut std::collections::HashSet<String>) {
        match ty {
            Ty::Generic { base, args }
                if base == "Vec"
                    || base == "Option"
                    || base == "Result"
                    || base == "Missing"
                    || bounded_vec_cap(base).is_some()
                    || bounded_region_vec_info(base).is_some()
                    || arena_vec_region(base).is_some() =>
            {
                out.insert(Self::inst_key(base, args));
                for a in args {
                    Self::record_print_insts(a, out);
                }
            }
            Ty::Generic { base, args } if base == "Mat" => {
                out.insert(Self::inst_key(base, args));
            }
            Ty::Generic { base, args } if base == "Factor" => {
                out.insert(Self::inst_key(base, args));
            }
            Ty::Generic { base, args } if bounded_str_cap(base).is_some() => {
                out.insert(Self::inst_key(base, args));
            }
            _ => {}
        }
    }

    fn check_bounded_vec_method(
        &mut self,
        span: Span,
        cap: usize,
        elem: &Ty,
        method: &str,
        method_span: Span,
        args: &[Expr],
    ) -> Ty {
        let opt_of = |t: Ty| Ty::Generic {
            base: "Option".to_string(),
            args: vec![t],
        };
        let res_unit_str = || Ty::Generic {
            base: "Result".to_string(),
            args: vec![Ty::Unit, Ty::Str],
        };
        match method {
            "len" | "capacity" => {
                if !args.is_empty() {
                    self.err("E0201", span, format!("`{}` takes no arguments", method), None);
                }
                Ty::Int64
            }
            "is_empty" | "is_full" => {
                if !args.is_empty() {
                    self.err("E0201", span, format!("`{}` takes no arguments", method), None);
                }
                Ty::Bool
            }
            "clear" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`clear` takes no arguments", None);
                }
                Ty::Unit
            }
            "push" => {
                if args.len() != 1 {
                    self.err("E0201", span, "`push` takes exactly 1 argument", None);
                } else {
                    let saved_exp = self.expected.replace(elem.clone());
                    let at = self.check_expr(&args[0]);
                    self.expected = saved_exp;
                    if at != *elem && !ty_has_error(&at) && !ty_has_error(elem) {
                        self.err(
                            "E0201",
                            args[0].span,
                            format!("`push` expects {}, found {}", elem.name(), at.name()),
                            None,
                        );
                    }
                }
                res_unit_str()
            }
            "pop" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`pop` takes no arguments", None);
                }
                opt_of(elem.clone())
            }
            "get" => {
                if args.len() != 1 {
                    self.err("E0201", span, "`get` takes exactly 1 argument", None);
                } else {
                    let at = self.check_expr(&args[0]);
                    if !matches!(at, Ty::Int32 | Ty::Int64) && !ty_has_error(&at) {
                        self.err(
                            "E0201",
                            args[0].span,
                            format!("`get` expects an integer index, found {}", at.name()),
                            None,
                        );
                    }
                }
                opt_of(elem.clone())
            }
            _ => {
                self.err(
                    "E0401",
                    method_span,
                    format!("unknown method `{}` on BoundedVec<{}, {}>", method, elem.name(), cap),
                    Some("available: len, capacity, is_empty, is_full, push, pop, get, clear".into()),
                );
                Ty::Error
            }
        }
    }

    fn check_bounded_str_method(
        &mut self,
        span: Span,
        cap: usize,
        method: &str,
        method_span: Span,
        args: &[Expr],
    ) -> Ty {
        match method {
            "len" | "capacity" => {
                if !args.is_empty() {
                    self.err("E0201", span, format!("`{}` takes no arguments", method), None);
                }
                Ty::Int64
            }
            "is_empty" | "is_full" => {
                if !args.is_empty() {
                    self.err("E0201", span, format!("`{}` takes no arguments", method), None);
                }
                Ty::Bool
            }
            "clear" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`clear` takes no arguments", None);
                }
                Ty::Unit
            }
            "as_str" => {
                if !args.is_empty() {
                    self.err("E0201", span, "`as_str` takes no arguments", None);
                }
                Ty::Str
            }
            "push_str" => {
                if args.len() != 1 {
                    self.err("E0201", span, "`push_str` takes exactly 1 argument", None);
                } else {
                    let at = self.check_expr(&args[0]);
                    let ok = matches!(&at, Ty::Reference { inner, .. } if **inner == Ty::Str)
                        || at == Ty::Str;
                    if !ok && !ty_has_error(&at) {
                        self.err(
                            "E0201",
                            args[0].span,
                            format!("`push_str` expects Reference<String> or String, found {}", at.name()),
                            None,
                        );
                    }
                }
                Ty::Generic {
                    base: "Result".to_string(),
                    args: vec![Ty::Unit, Ty::Str],
                }
            }
            _ => {
                self.err(
                    "E0401",
                    method_span,
                    format!("unknown method `{}` on BoundedString<{}>", method, cap),
                    Some("available: len, capacity, is_empty, is_full, push_str, as_str, clear".into()),
                );
                Ty::Error
            }
        }
    }

    fn check_call(&mut self, id: crate::ast::NodeId, span: Span, name: &str, args: &[Expr]) -> Ty {
        self.tag_effects(builtin_effects(name));
        // Wasm gates: no sockets/subprocess/dynamic-loading under WASI
        // preview1. Checked here centrally so every wrapper (stdlib
        // std.net/std.http/std.sys, direct builtin use) is covered.
        let net_allowed_on_p2 = wasip2_target()
            && matches!(
                name,
                "net_tcp_connect" | "net_tcp_listen" | "net_tcp_accept"
                    | "net_tcp_local_port" | "net_tcp_read" | "net_tcp_write"
                    | "net_close" | "net_poll_read"
            );
        // TLS on p2 works only static-linked against OpenSSL wasi
        // archives supplied via CREMONA_WASM_FOREIGN_ARCHIVES.
        let tls_allowed_on_p2 = wasip2_target()
            && matches!(
                name,
                "tls_tcp_connect" | "tls_close" | "tls_ssl_read" | "tls_ssl_write"
            )
            && (std::env::var_os("CREMONA_WASM_FOREIGN_ARCHIVES")
                .is_some_and(|v| !v.is_empty())
                || std::env::var_os("CREMONA_WASM_OPENSSL_DIR")
                    .is_some_and(|v| !v.is_empty()));
        if wasm_target()
            && !net_allowed_on_p2
            && !tls_allowed_on_p2
            && matches!(
                name,
                "sys_run" | "sys_capture" | "net_tcp_connect" | "net_tcp_listen"
                    | "net_tcp_accept" | "net_tcp_local_port" | "net_tcp_read"
                    | "net_tcp_write" | "net_close" | "net_poll_read"
                    | "tls_ssl_read" | "tls_ssl_write" | "tls_tcp_connect"
                    | "tls_close" | "sqlite_open_db"
                    | "sqlite_close_db" | "sqlite_exec_sql" | "sqlite_query_sql"
                    | "sqlite_last_rowid" | "zlib_compress_bytes"
                    | "zlib_uncompress_bytes"
            )
        {
            // Recorded, not immediately rejected: stdlib wrappers call
            // these builtins legitimately on native. Reachability from
            // the entry point decides at the end of checking.
            if let Some(fid) = self.cur_fn_id {
                self.gated_sites
                    .entry(fid)
                    .or_default()
                    .push((span, name.to_string()));
            }
            // Fall through: normal branch typing keeps codegen total
            // for unreachable stdlib bodies; reachability decides errors.
        }
        // `println` is the 0.1.0 output builtin (builtin dispatch, same
        // mechanism as the old `print`); `print` remains as a deprecated
        // alias (W1002). Both borrow their argument.
        if name == "println" || name == "print" || name == "write" {
            if name == "print" {
                self.warn("W1002", span, "`print` is deprecated; use `println`");
            }
            if args.len() != 1 {
                self.err(
                    "E0201",
                    span,
                    format!("`{}` takes exactly 1 argument, found {}", name, args.len()),
                    None,
                );
                return Ty::Error;
            }
            let t = self.check_expr(&args[0]);
            if ty_has_error(&t) {
                // Poison from an already-reported error (e.g. unknown
                // variable): stay silent instead of cascading.
                return Ty::Error;
            }
            if !Self::printable(&t) {
                self.err(
                    "E0201",
                    span,
                    format!(
                        "`{}` supports Int32/Int64/Float64/Bool/String, Vec<T>, Option<T>, Result<T, E>, Missing<T>, Mat, Factor (of printable types); found {}",
                        name,
                        t.name()
                    ),
                    None,
                );
            } else {
                Self::record_print_insts(&t, &mut self.print_insts);
                // `Factor` printing nests `Vec<String>`/`Vec<Int32>`
                // formatters; record those layouts too (like `Mat`, the
                // outer key alone is not enough for codegen).
                if matches!(&t, Ty::Generic { base, args } if base == "Factor" && args.is_empty()) {
                    let sv = Ty::Generic {
                        base: "Vec".to_string(),
                        args: vec![Ty::Str],
                    };
                    let iv = Ty::Generic {
                        base: "Vec".to_string(),
                        args: vec![Ty::Int32],
                    };
                    Self::record_print_insts(&sv, &mut self.print_insts);
                    Self::record_print_insts(&iv, &mut self.print_insts);
                    self.record_vec_inst(&Ty::Str);
                    self.record_vec_inst(&Ty::Int32);
                }
            }
            return Ty::Unit;
        }
        // Calling a function-valued parameter/local (`f(x)` where `f`
        // is declared with a fn type): delegate to the shared resolved
        // call path with the fn type's signature.
        if let Some(Ty::Fn { params, ret }) = self.lookup(name).map(|l| l.ty.clone()) {
            self.tag_effects(Effects { io: true, net: true, alloc: true });
            if self.cur_noalloc.is_some() {
                self.check_alloc_effect(
                    span,
                    &format!("calling function value `{}`", name),
                );
            }
            let n = params.len();
            let call = CallArgs {
                id,
                span,
                name,
                args,
                pt: params,
                rt: (*ret).clone(),
                pdims: vec![Dim::dimensionless(); n],
                ret_dim: Dim::dimensionless(),
            };
            return self.check_call_resolved(&call);
        }
        // Scripting subprocess spawns (std::sys): imp only, since `mode
        // exp` is hermetic. `sys_run` inherits stdio and returns the exit
        // status; `sys_capture` returns stdout (stderr inherits).
        if name == "sys_run" || name == "sys_capture" {
            if self.mode == Mode::Exp {
                self.err(
                    "E0401",
                    span,
                    format!("`{}` needs imp mode (`mode exp` is hermetic)", name),
                    Some("drop `mode exp;` or avoid subprocesses".into()),
                );
                return Ty::Error;
            }
            if args.len() != 1 {
                self.err(
                    "E0201",
                    span,
                    format!("`{}` takes exactly 1 argument, found {}", name, args.len()),
                    None,
                );
                return Ty::Error;
            }
            let at = self.check_expr(&args[0]);
            if at != Ty::Str && !ty_has_error(&at) {
                self.err(
                    "E0201",
                    args[0].span,
                    format!("`{}` expects a command `String`, found {}", name, at.name()),
                    None,
                );
            }
            if name == "sys_run" {
                return Ty::Int64;
            }
            self.record_ty(&Ty::Str);
            return Ty::Str;
        }
        // Scripting environment reads (std::sys): read-only, allowed in
        // every mode except hermetic runs. `sys_getenv` maps missing
        // names to `None`.
        if name == "sys_getenv" {
            if hermetic() {
                self.err(
                    "E0401",
                    span,
                    "`sys_getenv` is denied in hermetic runs (environment is an input)",
                    Some("drop `--hermetic` or thread the value as a parameter".into()),
                );
                return Ty::Error;
            }
            if args.len() != 1 {
                self.err(
                    "E0201",
                    span,
                    format!(
                        "`sys_getenv` takes exactly 1 argument, found {}",
                        args.len()
                    ),
                    None,
                );
                return Ty::Error;
            }
            let at = self.check_expr(&args[0]);
            if at != Ty::Str && !ty_has_error(&at) {
                self.err(
                    "E0201",
                    args[0].span,
                    format!("`sys_getenv` expects a `String` name, found {}", at.name()),
                    None,
                );
            }
            let ot = Ty::Generic {
                base: "Option".to_string(),
                args: vec![Ty::Str],
            };
            self.record_ty(&ot);
            return ot;
        }
        if name == "sys_time_unix" {
            if !args.is_empty() { self.err("E0201", span, "`sys_time_unix` takes no arguments", None); return Ty::Error; }
            return Ty::Int64;
        }
        if name == "sys_monotonic_ns" {
            if !args.is_empty() { self.err("E0201", span, "`sys_monotonic_ns` takes no arguments", None); return Ty::Error; }
            return Ty::Int64;
        }
        if name == "sys_sleep_ms" {
            if self.mode == Mode::Exp {
                self.err("E0401", span, "`sys_sleep_ms` needs imp mode (`mode exp` is hermetic)", Some("drop `mode exp;` or avoid sleeping".into()));
                return Ty::Error;
            }
            if args.len() != 1 { self.err("E0201", span, "`sys_sleep_ms` takes exactly 1 argument", None); return Ty::Error; }
            let at = self.check_expr(&args[0]);
            if !matches!(at, Ty::Int32 | Ty::Int64) && !ty_has_error(&at) {
                self.err("E0201", args[0].span, format!("`sys_sleep_ms` expects an integer ms value, found {}", at.name()), None);
            }
            return Ty::Int64;
        }
        if name == "sys_os_name" || name == "sys_os_arch" || name == "sys_cpu_count" || name == "sys_home_dir" || name == "sys_temp_dir" {
            if hermetic() {
                self.err("E0401", span, format!("`{}` is denied in hermetic runs (host metadata is an input)", name), Some("drop `--hermetic` or thread the value as a parameter".into()));
                return Ty::Error;
            }
            if !args.is_empty() { self.err("E0201", span, format!("`{}` takes no arguments", name), None); return Ty::Error; }
            if name == "sys_cpu_count" { return Ty::Int64; }
            self.record_ty(&Ty::Str);
            return Ty::Str;
        }
        if name == "sys_cwd" {
            if hermetic() {
                self.err(
                    "E0401",
                    span,
                    "`sys_cwd` is denied in hermetic runs (host metadata is an input)",
                    Some("drop `--hermetic` or thread the path as a parameter".into()),
                );
                return Ty::Str;
            }
            if !args.is_empty() {
                self.err(
                    "E0201",
                    span,
                    format!("`sys_cwd` takes no arguments, found {}", args.len()),
                    None,
                );
                return Ty::Error;
            }
            self.record_ty(&Ty::Str);
            return Ty::Str;
        }
        // `to_string` (J1): total conversions to `String` for the four
        // printable scalar types. Floats format with full precision.
        // Hidden `argv` collector (script `args`; see resolver synthesis).
        // Available in every mode; takes no arguments.
        if name == "__argv" {
            if !args.is_empty() {
                self.err(
                    "E0201",
                    span,
                    format!("`__argv` takes no arguments, found {}", args.len()),
                    None,
                );
                return Ty::Error;
            }
            let vt = Ty::Generic {
                base: "Vec".to_string(),
                args: vec![Ty::Str],
            };
            self.record_vec_inst(&Ty::Str);
            self.record_ty(&vt);
            return vt;
        }
        if name == "type_name" {
            // Batch 5: the checked type as a string literal (zero runtime;
            // codegen embeds `Ty::name()` directly).
            if args.len() != 1 {
                self.err(
                    "E0201",
                    span,
                    format!("`type_name` takes exactly 1 argument, found {}", args.len()),
                    None,
                );
                return Ty::Str;
            }
            self.check_expr(&args[0]);
            return Ty::Str;
        }
        if name == "to_string" {
            if args.len() != 1 {
                self.err(
                    "E0201",
                    span,
                    format!("`to_string` takes exactly 1 argument, found {}", args.len()),
                    None,
                );
                return Ty::Str;
            }
            let t = self.check_expr(&args[0]);
            return match t {
                Ty::Int32 | Ty::Int64 | Ty::Float64 | Ty::Bool | Ty::Str => Ty::Str,
                _ if ty_has_error(&t) => Ty::Str,
                _ => {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "`to_string` supports Int32/Int64/Float64/Bool/String, found {}",
                            t.name()
                        ),
                        None,
                    );
                Ty::Str
                }
            };
        } else if name == "read_file"
            || name == "read_file_limit"
            || name == "bytes_to_string"
            || name == "csv_rows"
            || name == "csv_bad_rows"
            || name == "json_rows"
        {
            return self.check_io_builtin(span, name, args);
        } else if name == "hash_str" {
            // K2: `hash_str(content): Int64` (FNV-1a over bytes).
            if args.len() != 1 {
                self.err(
                    "E0201",
                    span,
                    format!("`hash_str` takes exactly 1 argument, found {}", args.len()),
                    None,
                );
                return Ty::Int64;
            }
            let at = self.check_expr(&args[0]);
            if at != Ty::Str && !ty_has_error(&at) {
                self.err(
                    "E0201",
                    args[0].span,
                    format!("`hash_str` expects a String, found {}", at.name()),
                    None,
                );
            }
            return Ty::Int64;
        } else if name == "par_sum" {
            // K4: `par_sum(v: Vec<Float64>, nthreads: Int64): Float64`
            // (deterministic parallel blocked sum; see codegen).
            if args.len() != 2 {
                self.err(
                    "E0201",
                    span,
                    format!("`par_sum` takes exactly 2 arguments, found {}", args.len()),
                    None,
                );
                return Ty::Float64;
            }
            let at = self.check_expr(&args[0]);
            let want = Ty::Generic {
                base: "Vec".to_string(),
                args: vec![Ty::Float64],
            };
            if at != want && !ty_has_error(&at) {
                self.err(
                    "E0201",
                    args[0].span,
                    format!("`par_sum` expects Vec<Float64>, found {}", at.name()),
                    None,
                );
            } else {
                self.record_vec_inst(&Ty::Float64);
            }
            let bt = self.check_expr(&args[1]);
            if bt != Ty::Int64 && bt != Ty::Int32 && !ty_has_error(&bt) {
                self.err(
                    "E0201",
                    args[1].span,
                    format!("`par_sum` expects an Int thread count, found {}", bt.name()),
                    None,
                );
            }
            return Ty::Float64;
        } else if name == "par_map" {
            // `par_map(v, f, nthreads): Vec<Float64>` (F1): data-parallel
            // map over a named `(Float64) -> Float64` function; same
            // fixed-block, index-ordered discipline as `par_sum`, so all
            // thread counts agree bit-for-bit.
            if args.len() != 3 {
                self.err(
                    "E0201",
                    span,
                    format!("`par_map` takes exactly 3 arguments, found {}", args.len()),
                    None,
                );
                return Ty::Error;
            }
            let at = self.check_expr(&args[0]);
            let want = Ty::Generic {
                base: "Vec".to_string(),
                args: vec![Ty::Float64],
            };
            if at != want && !ty_has_error(&at) {
                self.err(
                    "E0201",
                    args[0].span,
                    format!("`par_map` expects Vec<Float64>, found {}", at.name()),
                    None,
                );
                return Ty::Error;
            }
            self.record_vec_inst(&Ty::Float64);
            let Some((ps, r)) = self.fun_value_sig(&args[1], "par_map", 1, &[Ty::Float64]) else {
                return Ty::Error;
            };
            if ps.iter().any(ty_has_error) || ty_has_error(&r) {
                return Ty::Error;
            }
            if ps.len() != 1 || ps[0] != Ty::Float64 {
                self.err(
                    "E0201",
                    args[1].span,
                    format!(
                        "`par_map` function must take exactly one Float64 (found {})",
                        if ps.is_empty() {
                            "no arguments".to_string()
                        } else {
                            ps.iter().map(|p| p.name()).collect::<Vec<_>>().join(", ")
                        }
                    ),
                    None,
                );
                return Ty::Error;
            }
            if r != Ty::Float64 && !ty_has_error(&r) {
                self.err(
                    "E0201",
                    args[1].span,
                    format!(
                        "`par_map` function must return Float64 (found {})",
                        r.name()
                    ),
                    None,
                );
                return Ty::Error;
            }
            let ct = self.check_expr(&args[2]);
            if ct != Ty::Int64 && ct != Ty::Int32 && !ty_has_error(&ct) {
                self.err(
                    "E0201",
                    args[2].span,
                    format!("`par_map` expects an Int thread count, found {}", ct.name()),
                    None,
                );
                return Ty::Error;
            }
            let vt = Ty::Generic {
                base: "Vec".to_string(),
                args: vec![Ty::Float64],
            };
            self.record_vec_inst(&Ty::Float64);
            self.record_ty(&vt);
            return vt;
        } else if name == "seq" {
            // Stepped integer sequence `seq(lo, hi, by): Vec<Int64>`
            // (R-compatible emptiness; `by == 0` traps; bounds must not
            // overflow Int64).
            if args.len() != 3 {
                self.err(
                    "E0201",
                    span,
                    format!("`seq` takes exactly 3 arguments, found {}", args.len()),
                    None,
                );
                return Ty::Error;
            }
            for (i, a) in args.iter().enumerate() {
                let at = self.check_expr(a);
                if at != Ty::Int64 && at != Ty::Int32 && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        a.span,
                        format!(
                            "`seq` argument {} must be an Int, found {}",
                            i + 1,
                            at.name()
                        ),
                        None,
                    );
                }
            }
            let vt = Ty::Generic {
                base: "Vec".to_string(),
                args: vec![Ty::Int64],
            };
            self.record_vec_inst(&Ty::Int64);
            self.record_ty(&vt);
            return vt;
        } else if name == "is_in" {
            // Membership (`%in%`): both sides `Vec<T>` for scalar T;
            // NaN never matches (documented difference from R's match).
            if args.len() != 2 {
                self.err(
                    "E0201",
                    span,
                    format!("`is_in` takes exactly 2 arguments, found {}", args.len()),
                    None,
                );
                return Ty::Error;
            }
            let at = self.check_expr(&args[0]);
            let bt = self.check_expr(&args[1]);
            let scalar =
                |t: &Ty| matches!(t, Ty::Int32 | Ty::Int64 | Ty::Float64 | Ty::Bool | Ty::Str);
            let ok = match (&at, &bt) {
                (Ty::Generic { base: ab, args: aa }, Ty::Generic { base: bb, args: ba })
                    if ab == "Vec" && bb == "Vec" && aa.len() == 1 && ba.len() == 1 =>
                {
                    aa[0] == ba[0] && scalar(&aa[0])
                }
                _ => false,
            };
            if !ok && !ty_has_error(&at) && !ty_has_error(&bt) {
                self.err(
                    "E0201",
                    span,
                    format!(
                        "`is_in` needs two `Vec<T>` of one scalar type, found {} and {}",
                        at.name(),
                        bt.name()
                    ),
                    None,
                );
                return Ty::Error;
            }
            let elem = match &at {
                Ty::Generic { args, .. } if args.len() == 1 => args[0].clone(),
                _ => Ty::Error,
            };
            let bt = Ty::Generic {
                base: "Vec".to_string(),
                args: vec![Ty::Bool],
            };
            self.record_vec_inst(&Ty::Bool);
            self.record_ty(&bt);
            self.is_in_insts.insert(elem.name());
            return bt;
        } else if name == "mat_outer" {
            // Outer product of two `Vec<Float64>` (R `outer`).
            if args.len() != 2 {
                self.err(
                    "E0201",
                    span,
                    format!(
                        "`mat_outer` takes exactly 2 arguments, found {}",
                        args.len()
                    ),
                    None,
                );
                return Ty::Error;
            }
            let want = Ty::Generic {
                base: "Vec".to_string(),
                args: vec![Ty::Float64],
            };
            for (i, a) in args.iter().enumerate() {
                let at = self.check_expr(a);
                if at != want && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        a.span,
                        format!(
                            "`mat_outer` argument {} must be Vec<Float64>, found {}",
                            i + 1,
                            at.name()
                        ),
                        None,
                    );
                }
            }
            let mat_ty = Ty::Generic {
                base: "Mat".to_string(),
                args: vec![],
            };
            self.record_ty(&mat_ty);
            return mat_ty;
        } else if name == "mat_kron" {
            // Kronecker product of two `Mat` (R `kronecker`).
            if args.len() != 2 {
                self.err(
                    "E0201",
                    span,
                    format!("`mat_kron` takes exactly 2 arguments, found {}", args.len()),
                    None,
                );
                return Ty::Error;
            }
            let want = Ty::Generic {
                base: "Mat".to_string(),
                args: vec![],
            };
            for (i, a) in args.iter().enumerate() {
                let at = self.check_expr(a);
                if at != want && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        a.span,
                        format!(
                            "`mat_kron` argument {} must be Mat, found {}",
                            i + 1,
                            at.name()
                        ),
                        None,
                    );
                }
            }
            self.record_ty(&want);
            return want;
        } else if name == "sqrt" {
            // Guarded hardware/libm square root. The runtime helper handles
            // negative, zero, and non-finite values; the positive finite path
            // is the correctly rounded IEEE operation.
            if args.len() != 1 {
                self.err(
                    "E0201",
                    span,
                    format!("`sqrt` takes exactly 1 argument, found {}", args.len()),
                    None,
                );
                return Ty::Error;
            }
            let at = self.check_expr(&args[0]);
            if at != Ty::Float64 && !ty_has_error(&at) {
                self.err(
                    "E0201",
                    args[0].span,
                    format!("`sqrt` expects Float64, found {}", at.name()),
                    None,
                );
            }
            return Ty::Float64;
        } else if name == "sin" || name == "cos" {
            // Libm trig (exact, correctly rounded; non-finite per IEEE).
            if args.len() != 1 {
                self.err(
                    "E0201",
                    span,
                    format!("`{}` takes exactly 1 argument, found {}", name, args.len()),
                    None,
                );
                return Ty::Error;
            }
            let at = self.check_expr(&args[0]);
            if at != Ty::Float64 && !ty_has_error(&at) {
                self.err(
                    "E0201",
                    args[0].span,
                    format!("`{}` expects Float64, found {}", name, at.name()),
                    None,
                );
            }
            return Ty::Float64;
        } else if name == "atan2" {
            if args.len() != 2 {
                self.err(
                    "E0201",
                    span,
                    format!("`atan2` takes exactly 2 arguments, found {}", args.len()),
                    None,
                );
                return Ty::Error;
            }
            for (i, a) in args.iter().enumerate() {
                let at = self.check_expr(a);
                if at != Ty::Float64 && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        a.span,
                        format!(
                            "`atan2` argument {} must be Float64, found {}",
                            i + 1,
                            at.name()
                        ),
                        None,
                    );
                }
            }
            return Ty::Float64;
        } else if name == "mat_zeros" || name == "mat_identity" {
            // M1: `mat_zeros(r, c)` / `mat_identity(n)` (Int args).
            let want_n = if name == "mat_zeros" { 2 } else { 1 };
            let mat_ty = Ty::Generic {
                base: "Mat".to_string(),
                args: vec![],
            };
            if args.len() != want_n {
                self.err(
                    "E0201",
                    span,
                    format!(
                        "`{}` takes exactly {} argument(s), found {}",
                        name,
                        want_n,
                        args.len()
                    ),
                    None,
                );
                return mat_ty;
            }
            for a in args {
                let at = self.check_expr(a);
                if at != Ty::Int64 && at != Ty::Int32 && !ty_has_error(&at) {
                    self.err(
                        "E0201",
                        a.span,
                        format!("`{}` expects Int dimensions, found {}", name, at.name()),
                        None,
                    );
                }
            }
            self.record_ty(&mat_ty);
            return mat_ty;
        } else if name == "mat_from_rows" {
            // M1: `mat_from_rows(Vec<Vec<Float64>>): Result<Mat, String>`
            // (ragged input is `Err`, never a trap).
            if args.len() != 1 {
                self.err(
                    "E0201",
                    span,
                    format!(
                        "`mat_from_rows` takes exactly 1 argument, found {}",
                        args.len()
                    ),
                    None,
                );
                return Ty::Generic {
                    base: "Result".to_string(),
                    args: vec![
                        Ty::Generic {
                            base: "Mat".to_string(),
                            args: vec![],
                        },
                Ty::Str,
                    ],
                };
            }
            let at = self.check_expr(&args[0]);
            let want = Ty::Generic {
                base: "Vec".to_string(),
                args: vec![Ty::Generic {
                    base: "Vec".to_string(),
                    args: vec![Ty::Float64],
                }],
            };
            if at != want && !ty_has_error(&at) {
                self.err(
                    "E0201",
                    args[0].span,
                    format!(
                        "`mat_from_rows` expects Vec<Vec<Float64>>, found {}",
                        at.name()
                    ),
                    None,
                );
            } else {
                self.record_ty(&at);
            }
            let t = Ty::Generic {
                base: "Result".to_string(),
                args: vec![
                    Ty::Generic {
                        base: "Mat".to_string(),
                        args: vec![],
                    },
                Ty::Str,
                ],
            };
            self.record_ty(&t);
            return t;
        } else if name == "factor_from_strings" {
            // F1: `factor_from_strings(Vec<String>): Factor` (levels in
            // first-appearance order; `""` inputs become code 0 = missing).
            if args.len() != 1 {
                self.err(
                    "E0201",
                    span,
                    format!(
                        "`factor_from_strings` takes exactly 1 argument, found {}",
                        args.len()
                    ),
                    None,
                );
                let f = Ty::Generic {
                    base: "Factor".to_string(),
                    args: vec![],
                };
                self.record_ty(&f);
                return f;
            }
            let at = self.check_expr(&args[0]);
            let want = Ty::Generic {
                base: "Vec".to_string(),
                args: vec![Ty::Str],
            };
            if at != want && !ty_has_error(&at) {
                self.err(
                    "E0201",
                    args[0].span,
                    format!(
                        "`factor_from_strings` expects Vec<String>, found {}",
                        at.name()
                    ),
                    None,
                );
            } else {
                self.record_ty(&at);
            }
            self.record_vec_inst(&Ty::Int32);
            let f = Ty::Generic {
                base: "Factor".to_string(),
                args: vec![],
            };
            self.record_ty(&f);
            return f;
        } else if name == "map" || name == "filter" || name == "fold" || name == "split_apply" || name == "process_blocks" {
            // C1 (Stage 1): functionals over NAMED functions (closures are
            // deferred; anything but a bare `fun` name is E0401). Element
            // and result types are scalars/String (first-order kernels).
            return self.check_functional(span, name, args);
        } else if name == "write_file" {
            // J6: `write_file(path, content): Result<Int64, String>`
            // (bytes written).
            if hermetic() {
                self.err(
                    "E0401",
                    span,
                    "`write_file` is denied in hermetic runs (filesystem is an input)",
                    Some("drop `--hermetic` or return the bytes to the caller".into()),
                );
                return self.io_result_int();
            }
            if args.len() != 2 {
                self.err(
                    "E0201",
                    span,
                    format!(
                        "`write_file` takes exactly 2 arguments, found {}",
                        args.len()
                    ),
                    None,
                );
                return self.io_result_int();
            }
            let pt = self.check_expr(&args[0]);
            if pt != Ty::Str && !ty_has_error(&pt) {
                self.err(
                    "E0201",
                    args[0].span,
                    format!("`write_file` expects a String path, found {}", pt.name()),
                    None,
                );
            }
            let ct = self.check_expr(&args[1]);
            if ct != Ty::Str && !ty_has_error(&ct) {
                self.err(
                    "E0201",
                    args[1].span,
                    format!("`write_file` expects String content, found {}", ct.name()),
                    None,
                );
            }
            return self.io_result_int();
        } else if name == "sys_mmap_open" {
            // `sys_mmap_open(path): Result<MappedFile, String>` (read-only mapping).
            let res_ty = Ty::Generic {
                base: "Result".to_string(),
                args: vec![
                    Ty::Generic { base: "MappedFile".to_string(), args: vec![] },
                    Ty::Str,
                ],
            };
            self.record_ty(&res_ty);
            if hermetic() {
                self.err("E0401", span, "`sys_mmap_open` is denied in hermetic runs (filesystem is an input)", Some("drop `--hermetic` or pass data through a parameter".into()));
                return res_ty;
            }
            if args.len() != 1 {
                self.err("E0201", span, format!("`sys_mmap_open` takes exactly 1 argument, found {}", args.len()), None);
                return res_ty;
            }
            let pt = self.check_expr(&args[0]);
            if pt != Ty::Str && !ty_has_error(&pt) {
                self.err("E0201", args[0].span, format!("`sys_mmap_open` expects a String path, found {}", pt.name()), None);
            }
            return res_ty;
        } else if name == "sys_open" {
            // `sys_open(path): Result<FileHandle, String>` (read/write fd).
            let res_ty = Ty::Generic {
                base: "Result".to_string(),
                args: vec![
                    Ty::Generic { base: "FileHandle".to_string(), args: vec![] },
                    Ty::Str,
                ],
            };
            self.record_ty(&res_ty);
            if hermetic() {
                self.err("E0401", span, "`sys_open` is denied in hermetic runs (filesystem is an input)", Some("drop `--hermetic` or pass data through a parameter".into()));
                return res_ty;
            }
            if args.len() != 1 {
                self.err("E0201", span, format!("`sys_open` takes exactly 1 argument, found {}", args.len()), None);
                return res_ty;
            }
            let pt = self.check_expr(&args[0]);
            if pt != Ty::Str && !ty_has_error(&pt) {
                self.err("E0201", args[0].span, format!("`sys_open` expects a String path, found {}", pt.name()), None);
            }
            return res_ty;
        } else if name == "read_file_range" {
            // `read_file_range(path, lo, len): Result<String, String>`
            // (clamped chunk; empty past EOF).
            if hermetic() {
                self.err(
                    "E0401",
                    span,
                    "`read_file_range` is denied in hermetic runs (filesystem is an input)",
                    Some("drop `--hermetic` or pass data through a parameter".into()),
                );
                return self.io_result_str();
            }
            if args.len() != 3 {
                self.err("E0201", span, format!("`read_file_range` takes exactly 3 arguments, found {}", args.len()), None);
                return self.io_result_str();
            }
            let pt = self.check_expr(&args[0]);
            if pt != Ty::Str && !ty_has_error(&pt) {
                self.err("E0201", args[0].span, format!("`read_file_range` expects a String path, found {}", pt.name()), None);
            }
            for i in 1..3 {
                let at = self.check_expr(&args[i]);
                if at == Ty::Int32 {
                    self.types.insert(args[i].id, Ty::Int64);
                } else if at != Ty::Int64 && !ty_has_error(&at) {
                    self.err("E0201", args[i].span, format!("`read_file_range` arg {} expects Int64, found {}", i, at.name()), None);
                }
            }
            return self.io_result_str();
        } else if name == "append_file" {
            // `append_file(path, content): Result<Int64, String>` (bytes appended).
            if hermetic() {
                self.err(
                    "E0401",
                    span,
                    "`append_file` is denied in hermetic runs (filesystem is an input)",
                    Some("drop `--hermetic` or return the bytes to the caller".into()),
                );
                return self.io_result_int();
            }
            if args.len() != 2 {
                self.err("E0201", span, format!("`append_file` takes exactly 2 arguments, found {}", args.len()), None);
                return self.io_result_int();
            }
            let pt = self.check_expr(&args[0]);
            if pt != Ty::Str && !ty_has_error(&pt) {
                self.err("E0201", args[0].span, format!("`append_file` expects a String path, found {}", pt.name()), None);
            }
            let ct = self.check_expr(&args[1]);
            if ct != Ty::Str && !ty_has_error(&ct) {
                self.err("E0201", args[1].span, format!("`append_file` expects String content, found {}", ct.name()), None);
            }
            return self.io_result_int();
        } else if name == "fs_exists" || name == "fs_is_dir" || name == "fs_is_file" {
            if hermetic() {
                self.err("E0401", span, format!("`{}` is denied in hermetic runs (filesystem is an input)", name), Some("drop `--hermetic`".into()));
                return Ty::Bool;
            }
            if args.len() != 1 {
                self.err("E0201", span, format!("`{}` takes 1 argument, found {}", name, args.len()), None);
                return Ty::Bool;
            }
            let pt = self.check_expr(&args[0]);
            if pt != Ty::Str && !ty_has_error(&pt) {
                self.err("E0201", args[0].span, format!("`{}` expects a String path, found {}", name, pt.name()), None);
            }
            return Ty::Bool;
        } else if name == "fs_size"
            || name == "fs_mtime"
            || name == "fs_mkdir"
            || name == "fs_rmdir"
            || name == "fs_remove"
            || name == "fs_chdir"
        {
            if hermetic() {
                self.err("E0401", span, format!("`{}` is denied in hermetic runs (filesystem is an input)", name), Some("drop `--hermetic`".into()));
                return self.io_result_int();
            }
            if args.len() != 1 {
                self.err("E0201", span, format!("`{}` takes 1 argument, found {}", name, args.len()), None);
                return self.io_result_int();
            }
            let pt = self.check_expr(&args[0]);
            if pt != Ty::Str && !ty_has_error(&pt) {
                self.err("E0201", args[0].span, format!("`{}` expects a String path, found {}", name, pt.name()), None);
            }
            return self.io_result_int();
        } else if name == "fs_rename" {
            if hermetic() {
                self.err("E0401", span, "`fs_rename` is denied in hermetic runs (filesystem is an input)", Some("drop `--hermetic`".into()));
                return self.io_result_int();
            }
            if args.len() != 2 {
                self.err("E0201", span, format!("`fs_rename` takes 2 arguments, found {}", args.len()), None);
                return self.io_result_int();
            }
            for (i, a) in args.iter().enumerate() {
                let pt = self.check_expr(a);
                if pt != Ty::Str && !ty_has_error(&pt) {
                    self.err("E0201", a.span, format!("`fs_rename` arg {} expects String, found {}", i, pt.name()), None);
                }
            }
            return self.io_result_int();
        } else if name == "fs_list_dir" {
            let vec_str = Ty::Generic { base: "Vec".to_string(), args: vec![Ty::Str] };
            let res_ty = Ty::Generic { base: "Result".to_string(), args: vec![vec_str.clone(), Ty::Str] };
            self.record_ty(&vec_str);
            self.record_ty(&res_ty);
            if hermetic() {
                self.err("E0401", span, "`fs_list_dir` is denied in hermetic runs (filesystem is an input)", Some("drop `--hermetic`".into()));
                return res_ty;
            }
            if args.len() != 1 {
                self.err("E0201", span, format!("`fs_list_dir` takes 1 argument, found {}", args.len()), None);
                return res_ty;
            }
            let pt = self.check_expr(&args[0]);
            if pt != Ty::Str && !ty_has_error(&pt) {
                self.err("E0201", args[0].span, format!("`fs_list_dir` expects a String path, found {}", pt.name()), None);
            }
            return res_ty;
        } else if name == "net_tcp_connect" || name == "net_tcp_listen"
            || name == "tls_tcp_connect" {
            if hermetic() {
                self.err("E0401", span, format!("`{}` is denied in hermetic runs (network is external)", name), Some("drop `--hermetic`".into()));
                return self.io_result_int();
            }
            if args.len() != 2 {
                self.err("E0201", span, format!("`{}` takes 2 arguments, found {}", name, args.len()), None);
                return self.io_result_int();
            }
            let ht = self.check_expr(&args[0]);
            if ht != Ty::Str && !ty_has_error(&ht) {
                self.err("E0201", args[0].span, format!("`{}` expects String host, found {}", name, ht.name()), None);
            }
            let pt = self.check_expr(&args[1]);
            if !matches!(pt, Ty::Int32 | Ty::Int64) && !ty_has_error(&pt) {
                self.err("E0201", args[1].span, format!("`{}` expects integer port, found {}", name, pt.name()), None);
            }
            return self.io_result_int();
        } else if name == "net_tcp_accept" || name == "net_tcp_local_port" {
            if hermetic() {
                self.err("E0401", span, format!("`{}` is denied in hermetic runs (network is external)", name), Some("drop `--hermetic`".into()));
                return self.io_result_int();
            }
            if args.len() != 1 {
                self.err("E0201", span, format!("`{}` takes 1 argument, found {}", name, args.len()), None);
                return self.io_result_int();
            }
            let ft = self.check_expr(&args[0]);
            if !matches!(ft, Ty::Int32 | Ty::Int64) && !ty_has_error(&ft) {
                self.err("E0201", args[0].span, format!("`{}` expects integer fd, found {}", name, ft.name()), None);
            }
            return self.io_result_int();
        } else if name == "net_tcp_read" {
            let res_ty = Ty::Generic { base: "Result".to_string(), args: vec![Ty::Str, Ty::Str] };
            self.record_ty(&res_ty);
            if hermetic() {
                self.err("E0401", span, "`net_tcp_read` is denied in hermetic runs (network is external)", Some("drop `--hermetic`".into()));
                return res_ty;
            }
            if args.len() != 2 {
                self.err("E0201", span, format!("`net_tcp_read` takes 2 arguments, found {}", args.len()), None);
                return res_ty;
            }
            let ft = self.check_expr(&args[0]);
            if !matches!(ft, Ty::Int32 | Ty::Int64) && !ty_has_error(&ft) {
                self.err("E0201", args[0].span, format!("`net_tcp_read` expects integer fd, found {}", ft.name()), None);
            }
            let mt = self.check_expr(&args[1]);
            if !matches!(mt, Ty::Int32 | Ty::Int64) && !ty_has_error(&mt) {
                self.err("E0201", args[1].span, format!("`net_tcp_read` expects integer max_bytes, found {}", mt.name()), None);
            }
            return res_ty;
        } else if name == "net_tcp_write" {
            if hermetic() {
                self.err("E0401", span, "`net_tcp_write` is denied in hermetic runs (network is external)", Some("drop `--hermetic`".into()));
                return self.io_result_int();
            }
            if args.len() != 2 {
                self.err("E0201", span, format!("`net_tcp_write` takes 2 arguments, found {}", args.len()), None);
                return self.io_result_int();
            }
            let ft = self.check_expr(&args[0]);
            if !matches!(ft, Ty::Int32 | Ty::Int64) && !ty_has_error(&ft) {
                self.err("E0201", args[0].span, format!("`net_tcp_write` expects integer fd, found {}", ft.name()), None);
            }
            let dt = self.check_expr(&args[1]);
            if dt != Ty::Str && !ty_has_error(&dt) {
                self.err("E0201", args[1].span, format!("`net_tcp_write` expects String, found {}", dt.name()), None);
            }
            return self.io_result_int();
        } else if name == "net_close" {
            if hermetic() {
                self.err("E0401", span, "`net_close` is denied in hermetic runs (network is external)", Some("drop `--hermetic`".into()));
                return Ty::Int64;
            }
            if args.len() != 1 {
                self.err("E0201", span, format!("`net_close` takes 1 argument, found {}", args.len()), None);
                return Ty::Int64;
            }
            let ft = self.check_expr(&args[0]);
            if !matches!(ft, Ty::Int32 | Ty::Int64) && !ty_has_error(&ft) {
                self.err("E0201", args[0].span, format!("`net_close` expects integer fd, found {}", ft.name()), None);
            }
            return Ty::Int64;
        } else if name == "tls_close" {
            if hermetic() {
                self.err("E0401", span, "`tls_close` is denied in hermetic runs (network is external)", Some("drop `--hermetic`".into()));
                return Ty::Int64;
            }
            if args.len() != 1 {
                self.err("E0201", span, format!("`tls_close` takes 1 argument, found {}", args.len()), None);
                return Ty::Int64;
            }
            let ft = self.check_expr(&args[0]);
            if !matches!(ft, Ty::Int32 | Ty::Int64) && !ty_has_error(&ft) {
                self.err("E0201", args[0].span, format!("`tls_close` expects integer ssl handle, found {}", ft.name()), None);
            }
            return Ty::Int64;
        } else if name == "bit_and"
            || name == "bit_or"
            || name == "bit_xor"
            || name == "bit_lshift"
            || name == "bit_rshift"
            || name == "bit_arshift"
            || name == "bit_rotl32"
            || name == "bit_rotr32"
            || name == "bit_rotr64"
        {
            if args.len() != 2 {
                self.err("E0201", span, format!("`{}` takes 2 arguments, found {}", name, args.len()), None);
                return Ty::Int64;
            }
            for a in args {
                let t = self.check_expr(a);
                if !matches!(t, Ty::Int32 | Ty::Int64) && !ty_has_error(&t) {
                    self.err("E0201", a.span, format!("`{}` expects integer, found {}", name, t.name()), None);
                }
            }
            return Ty::Int64;
        } else if name == "bit_not" {
            if args.len() != 1 {
                self.err("E0201", span, format!("`bit_not` takes 1 argument, found {}", args.len()), None);
                return Ty::Int64;
            }
            let t = self.check_expr(&args[0]);
            if !matches!(t, Ty::Int32 | Ty::Int64) && !ty_has_error(&t) {
                self.err("E0201", args[0].span, format!("`bit_not` expects integer, found {}", t.name()), None);
            }
            return Ty::Int64;
        } else if name == "sys_isatty" {
            if hermetic() {
                self.err("E0401", span, "`sys_isatty` is denied in hermetic runs", Some("drop `--hermetic`".into()));
                return Ty::Bool;
            }
            if args.len() != 1 {
                self.err("E0201", span, format!("`sys_isatty` takes 1 argument, found {}", args.len()), None);
                return Ty::Bool;
            }
            let t = self.check_expr(&args[0]);
            if !matches!(t, Ty::Int32 | Ty::Int64) && !ty_has_error(&t) {
                self.err("E0201", args[0].span, format!("`sys_isatty` expects integer fd, found {}", t.name()), None);
            }
            return Ty::Bool;
        } else if name == "sys_urandom_bytes" {
            let vec_i64 = Ty::Generic { base: "Vec".to_string(), args: vec![Ty::Int64] };
            let res_ty = Ty::Generic { base: "Result".to_string(), args: vec![vec_i64.clone(), Ty::Str] };
            self.record_ty(&vec_i64);
            self.record_ty(&res_ty);
            if hermetic() {
                self.err("E0401", span, "`sys_urandom_bytes` is denied in hermetic runs", Some("drop `--hermetic`".into()));
                return res_ty;
            }
            if args.len() != 1 {
                self.err("E0201", span, format!("`sys_urandom_bytes` takes 1 argument, found {}", args.len()), None);
                return res_ty;
            }
            let t = self.check_expr(&args[0]);
            if !matches!(t, Ty::Int32 | Ty::Int64) && !ty_has_error(&t) {
                self.err("E0201", args[0].span, format!("`sys_urandom_bytes` expects integer count, found {}", t.name()), None);
            }
            return res_ty;
        } else if name == "net_poll_read" {
            let vec_i64 = Ty::Generic { base: "Vec".to_string(), args: vec![Ty::Int64] };
            let res_ty = Ty::Generic { base: "Result".to_string(), args: vec![vec_i64.clone(), Ty::Str] };
            self.record_ty(&vec_i64);
            self.record_ty(&res_ty);
            if hermetic() {
                self.err("E0401", span, "`net_poll_read` is denied in hermetic runs", Some("drop `--hermetic`".into()));
                return res_ty;
            }
            if args.len() != 2 {
                self.err("E0201", span, format!("`net_poll_read` takes 2 arguments, found {}", args.len()), None);
                return res_ty;
            }
            let ft = self.check_expr(&args[0]);
            if ft != vec_i64 && !ty_has_error(&ft) {
                self.err("E0201", args[0].span, format!("`net_poll_read` expects Vec<Int64>, found {}", ft.name()), None);
            }
            let tt = self.check_expr(&args[1]);
            if !matches!(tt, Ty::Int32 | Ty::Int64) && !ty_has_error(&tt) {
                self.err("E0201", args[1].span, format!("`net_poll_read` expects integer timeout_ms, found {}", tt.name()), None);
            }
            return res_ty;
        } else if name == "sqlite_open_db" {
            if hermetic() {
                self.err("E0401", span, "`sqlite_open_db` is denied in hermetic runs", Some("drop `--hermetic`".into()));
                return self.io_result_int();
            }
            if args.len() != 1 {
                self.err("E0201", span, format!("`sqlite_open_db` takes 1 argument, found {}", args.len()), None);
                return self.io_result_int();
            }
            let t = self.check_expr(&args[0]);
            if t != Ty::Str && !ty_has_error(&t) {
                self.err("E0201", args[0].span, format!("`sqlite_open_db` expects String, found {}", t.name()), None);
            }
            return self.io_result_int();
        } else if name == "sqlite_close_db" || name == "sqlite_last_rowid" {
            if hermetic() {
                self.err("E0401", span, format!("`{}` is denied in hermetic runs", name), Some("drop `--hermetic`".into()));
                return Ty::Int64;
            }
            if args.len() != 1 {
                self.err("E0201", span, format!("`{}` takes 1 argument, found {}", name, args.len()), None);
                return Ty::Int64;
            }
            let t = self.check_expr(&args[0]);
            if !matches!(t, Ty::Int32 | Ty::Int64) && !ty_has_error(&t) {
                self.err("E0201", args[0].span, format!("`{}` expects integer db handle, found {}", name, t.name()), None);
            }
            return Ty::Int64;
        } else if name == "sqlite_exec_sql" {
            if hermetic() {
                self.err("E0401", span, "`sqlite_exec_sql` is denied in hermetic runs", Some("drop `--hermetic`".into()));
                return self.io_result_int();
            }
            if args.len() != 2 {
                self.err("E0201", span, format!("`sqlite_exec_sql` takes 2 arguments, found {}", args.len()), None);
                return self.io_result_int();
            }
            let dt = self.check_expr(&args[0]);
            if !matches!(dt, Ty::Int32 | Ty::Int64) && !ty_has_error(&dt) {
                self.err("E0201", args[0].span, format!("`sqlite_exec_sql` expects integer db handle, found {}", dt.name()), None);
            }
            let st = self.check_expr(&args[1]);
            if st != Ty::Str && !ty_has_error(&st) {
                self.err("E0201", args[1].span, format!("`sqlite_exec_sql` expects String sql, found {}", st.name()), None);
            }
            return self.io_result_int();
        } else if name == "sqlite_query_sql" {
            let row_ty = Ty::Generic { base: "Vec".to_string(), args: vec![Ty::Str] };
            let rows_ty = Ty::Generic { base: "Vec".to_string(), args: vec![row_ty.clone()] };
            let res_ty = Ty::Generic { base: "Result".to_string(), args: vec![rows_ty.clone(), Ty::Str] };
            self.record_ty(&row_ty);
            self.record_ty(&rows_ty);
            self.record_ty(&res_ty);
            if hermetic() {
                self.err("E0401", span, "`sqlite_query_sql` is denied in hermetic runs", Some("drop `--hermetic`".into()));
                return res_ty;
            }
            if args.len() != 2 {
                self.err("E0201", span, format!("`sqlite_query_sql` takes 2 arguments, found {}", args.len()), None);
                return res_ty;
            }
            let dt = self.check_expr(&args[0]);
            if !matches!(dt, Ty::Int32 | Ty::Int64) && !ty_has_error(&dt) {
                self.err("E0201", args[0].span, format!("`sqlite_query_sql` expects integer db handle, found {}", dt.name()), None);
            }
            let st = self.check_expr(&args[1]);
            if st != Ty::Str && !ty_has_error(&st) {
                self.err("E0201", args[1].span, format!("`sqlite_query_sql` expects String sql, found {}", st.name()), None);
            }
            return res_ty;
        } else if name == "tls_ssl_read" {
            let res_ty = Ty::Generic { base: "Result".to_string(), args: vec![Ty::Str, Ty::Str] };
            self.record_ty(&res_ty);
            if hermetic() {
                self.err("E0401", span, "`tls_ssl_read` is denied in hermetic runs", Some("drop `--hermetic`".into()));
                return res_ty;
            }
            if args.len() != 2 {
                self.err("E0201", span, format!("`tls_ssl_read` takes 2 arguments, found {}", args.len()), None);
                return res_ty;
            }
            let _ = self.check_expr(&args[0]);
            let _ = self.check_expr(&args[1]);
            return res_ty;
        } else if name == "tls_ssl_write" {
            if hermetic() {
                self.err("E0401", span, "`tls_ssl_write` is denied in hermetic runs", Some("drop `--hermetic`".into()));
                return self.io_result_int();
            }
            if args.len() != 2 {
                self.err("E0201", span, format!("`tls_ssl_write` takes 2 arguments, found {}", args.len()), None);
                return self.io_result_int();
            }
            let _ = self.check_expr(&args[0]);
            let _ = self.check_expr(&args[1]);
            return self.io_result_int();
        } else if name == "zlib_compress_bytes" {
            let vec_i64 = Ty::Generic { base: "Vec".to_string(), args: vec![Ty::Int64] };
            let res_ty = Ty::Generic { base: "Result".to_string(), args: vec![vec_i64.clone(), Ty::Str] };
            self.record_ty(&vec_i64);
            self.record_ty(&res_ty);
            if args.len() != 1 {
                self.err("E0201", span, format!("`zlib_compress_bytes` takes 1 argument, found {}", args.len()), None);
                return res_ty;
            }
            let dt = self.check_expr(&args[0]);
            if dt != Ty::Str && !ty_has_error(&dt) {
                self.err("E0201", args[0].span, format!("`zlib_compress_bytes` expects String, found {}", dt.name()), None);
            }
            return res_ty;
        } else if name == "zlib_uncompress_bytes" {
            let vec_i64 = Ty::Generic { base: "Vec".to_string(), args: vec![Ty::Int64] };
            let res_ty = Ty::Generic { base: "Result".to_string(), args: vec![Ty::Str, Ty::Str] };
            self.record_ty(&res_ty);
            if args.len() != 2 {
                self.err("E0201", span, format!("`zlib_uncompress_bytes` takes 2 arguments, found {}", args.len()), None);
                return res_ty;
            }
            let dt = self.check_expr(&args[0]);
            if dt != vec_i64 && !ty_has_error(&dt) {
                self.err("E0201", args[0].span, format!("`zlib_uncompress_bytes` expects Vec<Int64>, found {}", dt.name()), None);
            }
            let mt = self.check_expr(&args[1]);
            if !matches!(mt, Ty::Int32 | Ty::Int64) && !ty_has_error(&mt) {
                self.err("E0201", args[1].span, format!("`zlib_uncompress_bytes` expects integer max_out, found {}", mt.name()), None);
            }
            return res_ty;
        } else if name == "rng_seeded" {
            // J5: `rng_seeded(seed: Int64): Rng` (seed bits feed splitmix64).
            if args.len() != 1 {
                self.err(
                    "E0201",
                    span,
                    format!(
                        "`rng_seeded` takes exactly 1 argument, found {}",
                        args.len()
                    ),
                    None,
                );
                return Ty::Generic {
                    base: "Rng".to_string(),
                    args: vec![],
                };
            }
            let at = self.check_expr(&args[0]);
            if at != Ty::Int64 && at != Ty::Int32 && !ty_has_error(&at) {
                self.err(
                    "E0201",
                    args[0].span,
                    format!("`rng_seeded` expects an integer seed, found {}", at.name()),
                    None,
                );
            }
            let t = Ty::Generic {
                base: "Rng".to_string(),
                args: vec![],
            };
            self.record_ty(&t);
            return t;
        } else if (name == "Some" || name == "Ok" || name == "Err" || name == "Present")
            && !self.fun_name_exists(name)
        {
            let exp = self.expected.clone();
            return self.check_ctor_call(id, span, name, args, exp.as_ref());
        }
        if (name == "None" || name == "Missing") && !self.fun_name_exists(name) {
            self.err(
                "E0201",
                span,
                format!("`{}` takes no parentheses; write `{}`", name, name),
                None,
            );
            return Ty::Error;
        }
        let overloads = self.resolve_all(name, args.len());
        if overloads.len() > 1 {
            return self.check_overload_call(id, span, name, args, &overloads);
        }
        // Phase 8.2 `foreign "C"` call: type-check against the declaration.
        if let Some(fd) = self.foreign_decls.iter().find(|f| f.name == name).cloned() {
            if args.len() != fd.params.len() {
                self.err("E0201", span, format!("`{}` takes {} argument(s), found {}", name, fd.params.len(), args.len()), None);
            }
            for (a, p) in args.iter().zip(fd.params.iter()) {
                let at = self.check_expr(a);
                if at != p.ty && !ty_has_error(&at) && !ty_has_error(&p.ty) {
                    self.err("E0201", a.span, format!("argument expects {}, found {}", p.ty.name(), at.name()), None);
                }
            }
            self.insert(id, fd.ret.clone());
            return fd.ret.clone();
        }
        let fid_opt = self.resolve_fun(name, args.len());
        if let Some(fid) = fid_opt {
            self.record_edge(fid);
        }
        let (fid, pt, rt) = match fid_opt.and_then(|fid| self.sigs.get(&fid).map(|s| (fid, s))) {
            Some((fid, s)) => (fid, s.0.clone(), s.1.clone()),
            None => {
                // Tuple-struct construction `Meters(1.0)` lives in value position too.
                let qtype = self.resolve_type(name);
                if let Some(def) = qtype.as_ref().and_then(|q| self.structs.get(q)).cloned() {
                    if !def.is_tuple {
                        self.err(
                            "E0201",
                            span,
                            format!(
                                "`{}` is a struct with named fields; use `{} {{ ... }}`",
                                name, name
                            ),
                            None,
                        );
                        return Ty::Struct(qtype.clone().unwrap_or_else(|| name.to_string()));
                    }
                    let q = qtype.unwrap_or_else(|| name.to_string());
                    return self.check_tuple_ctor(span, name, &def.fields, args, Ty::Struct(q));
                }
                if self
                    .resolve_type(name)
                    .as_ref()
                    .is_some_and(|q| self.enums.contains_key(q))
                {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "`{}` is an enum; construct a variant with `{}::Variant(..)`",
                            name, name
                        ),
                        None,
                    );
                    return Ty::Enum(self.resolve_type(name).unwrap_or_else(|| name.to_string()));
                }
                // Same name, different arity: name the known arities (E0201:
                // the function exists, the call is wrong).
                let known = self.fun_arities(name);
                if known.is_empty() {
                    self.err(
                        "E0401",
                        span,
                        format!("unknown function `{}`", name),
                        Some("define it with `fun` before use".into()),
                    );
                } else {
                    let list = known
                        .iter()
                        .map(|a| a.to_string())
                        .collect::<Vec<_>>()
                        .join(" or ");
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "function `{}` takes {} argument(s), found {}",
                            name,
                            list,
                            args.len()
                        ),
                        Some("define an overload or fix the call".into()),
                    );
                }
                return Ty::Error;
            }
        };
        if self.cur_noalloc.is_some() && !self.fun_noalloc.get(&fid).copied().unwrap_or(false) {
            self.check_alloc_effect(
                span,
                &format!("calling non-`noalloc` function `{}`", name),
            );
        }
        let call = CallArgs {
            id,
            span,
            name,
            args,
            pt,
            rt,
            pdims: self.param_dims.get(&fid).cloned().unwrap_or_default(),
            ret_dim: self
                .dims
                .get(&fid)
                .cloned()
                .unwrap_or_else(Dim::dimensionless),
        };
        self.check_call_resolved(&call)
    }

    /// Shared call body after callee resolution: per-arg checks with
    /// expected-type pinning, unit dimensions, and borrow compatibility.
    /// Used by both the single-callee path and overload winners.
    fn check_call_resolved(&mut self, call: &CallArgs) -> Ty {
        let args = call.args;
        let pt = &call.pt;
        if args.len() != pt.len() {
            self.err(
                "E0201",
                call.span,
                format!(
                    "function `{}` takes {} arguments, found {}",
                    call.name,
                    pt.len(),
                    args.len()
                ),
                None,
            );
            return call.rt.clone();
        }
        let saved_btok = self.borrow_temp_ok;
        self.borrow_temp_ok = !matches!(call.rt, Ty::Reference { .. } | Ty::Pointer { .. });
        for (i, (a, p)) in args.iter().zip(pt.iter()).enumerate() {
            let saved_exp = self.expected.clone();
            self.expected = Some(p.clone());
            let at = match self.ctor_use(a) {
                Some((cn, cargs)) => self.check_ctor_call(a.id, a.span, &cn, &cargs, Some(p)),
                None => self.check_expr(a),
            };
            self.expected = saved_exp;
            // Units: argument dimension must match the parameter's
            // (literals pin; scales convert silently at codegen).
            if let Some(pdim) = call.pdims.get(i) {
                self.unify_dim(a, pdim, a.span, "argument");
            }
            // Reference compatibility: mutability + inner type must match;
            // elided lifetimes unify with anything (fresh inference at the
            // borrow); two explicit lifetimes must agree. A missing borrow
            // gets a targeted hint instead of a bare mismatch.
            let mut compat_ok = at == *p;
            let mut hint: Option<String> = None;
            match (p, &at) {
                (
                    Ty::Reference {
                        lifetime: pl,
                        mutable: pm,
                        inner: pi,
                    },
                    Ty::Reference {
                        lifetime: al,
                        mutable: am,
                        inner: ai,
                    },
                ) => {
                    let lts_ok = match (pl, al) {
                        (Some(x), Some(y)) => x == y,
                        _ => true,
                    };
                    // A shared (Read) parameter accepts a mutable borrow
                    // (downgrade); a mutable parameter requires one.
                    compat_ok = (!*pm || *am) && pi.as_ref() == ai.as_ref() && lts_ok;
                    if !compat_ok && hint.is_none() {
                        hint = Some("check mutability, inner type, and lifetimes".into());
                    }
                }
                (Ty::Reference { .. }, _) => {
                    compat_ok = false;
                    hint = Some("borrow the argument explicitly with `&`".into());
                }
                _ => {}
            }
            if !compat_ok && !ty_has_error(&at) && !ty_has_error(p) {
                self.err(
                    "E0201",
                    a.span,
                    format!(
                        "argument is {}, but parameter expects {}",
                        at.name(),
                        p.name()
                    ),
                    hint,
                );
            }
        }
        self.borrow_temp_ok = saved_btok;
        self.set_dim(call.id, call.ret_dim.clone());
        call.rt.clone()
    }

    /// Static overload choice: score raw arg types against every candidate
    /// signature (0 exact, 1 numeric latitude, 2 mismatch; errors tolerate).
    /// The winner runs the shared body, which pins literals and reports
    /// honestly; ties and raw-check failures stay single-diagnostic.
    fn check_overload_call(
        &mut self,
        id: crate::ast::NodeId,
        span: Span,
        name: &str,
        args: &[Expr],
        cands: &[crate::ast::NodeId],
    ) -> Ty {
        for cand in cands {
            self.record_edge(*cand);
        }
        let base_errs = self.errs.len();
        let saved_exp = self.expected.clone();
        self.expected = None;
        let mut raw: Vec<Ty> = vec![];
        for a in args {
            raw.push(match self.ctor_use(a) {
                Some((cn, cargs)) => self.check_ctor_call(a.id, a.span, &cn, &cargs, None),
                None => self.check_expr(a),
            });
        }
        self.expected = saved_exp;
        if self.errs.len() != base_errs {
            return Ty::Error;
        }
        let table: Vec<(crate::ast::NodeId, Vec<Ty>)> = cands
            .iter()
            .filter_map(|fid| self.sigs.get(fid).map(|(p, _)| (*fid, p.clone())))
            .collect();
        let winner = match Self::pick_overload(&table, &raw) {
            Some(fid) => fid,
            None => {
                let sigs = cands
                    .iter()
                    .filter_map(|fid| self.sigs.get(fid))
                    .map(|(ps, _)| ps.iter().map(|t| t.name()).collect::<Vec<_>>().join(", "))
                    .collect::<Vec<_>>()
                    .join(" | ");
                self.err(
                    "E0201",
                    span,
                    format!("ambiguous call to `{}` among ({})", name, sigs),
                    Some("annotate an argument or rename one overload".into()),
                );
                return Ty::Error;
            }
        };
        let (pt, rt) = match self.sigs.get(&winner) {
            Some((p, r)) => (p.clone(), r.clone()),
            None => return Ty::Error,
        };
        if self.cur_noalloc.is_some() && !self.fun_noalloc.get(&winner).copied().unwrap_or(false) {
            self.check_alloc_effect(
                span,
                &format!("calling non-`noalloc` function `{}`", name),
            );
        }
        let call = CallArgs {
            id,
            span,
            name,
            args,
            pt,
            rt,
            pdims: self.param_dims.get(&winner).cloned().unwrap_or_default(),
            ret_dim: self
                .dims
                .get(&winner)
                .cloned()
                .unwrap_or_else(Dim::dimensionless),
        };
        self.check_call_resolved(&call)
    }

    /// Shared overload picker: lowest total `overload_score` wins; ties and
    /// empty sets are `None` (callers emit their own diagnostic).
    fn pick_overload(
        table: &[(crate::ast::NodeId, Vec<Ty>)],
        against: &[Ty],
    ) -> Option<crate::ast::NodeId> {
        let mut best: Option<(u32, crate::ast::NodeId)> = None;
        let mut tied = false;
        for (fid, pts) in table {
            let score: u32 = against
                .iter()
                .zip(pts.iter())
                .map(|(a, p)| Self::overload_score(a, p))
                .sum();
            match best {
                Some((b, _)) if score < b => {
                    best = Some((score, *fid));
                    tied = false;
                }
                Some((b, _)) if score == b => {
                    tied = true;
                }
                None => {
                    best = Some((score, *fid));
                }
                _ => {}
            }
        }
        match best {
            Some((_, fid)) if !tied => Some(fid),
            _ => None,
        }
    }

    /// One-argument overload distance used by `check_overload_call`.
    fn overload_score(arg: &Ty, param: &Ty) -> u32 {
        if arg == param || ty_has_error(arg) || ty_has_error(param) {
            return 0;
        }
        if matches!(arg, Ty::Int32 | Ty::Int64 | Ty::Float64)
            && matches!(param, Ty::Int32 | Ty::Int64 | Ty::Float64)
        {
            return 1;
        }
        match (arg, param) {
            (Ty::Generic { base: ab, args: aa }, Ty::Generic { base: pb, args: pa })
                if ab == pb && aa.len() == pa.len() =>
            {
                aa.iter()
                    .zip(pa.iter())
                    .map(|(a, p)| Self::overload_score(a, p))
                    .sum()
            }
            _ => 2,
        }
    }

    /// Literal pinning (R2a): an unsuffixed literal side adopts a numeric
    /// other side when the value is exact (int literals to Int32/Int64
    /// in range, or to Float64 within 2^53; float literals to Float64).
    /// Suffixed casts and variables never convert. Returns the unified
    /// type plus the result dimension, adopting the other's dimension.
    fn pin_literal(
        &mut self,
        lt: &Ty,
        rt: &Ty,
        lhs: Option<&Expr>,
        rhs: Option<&Expr>,
        ld: &Dim,
        rd: &Dim,
    ) -> Option<(Ty, Dim)> {
        // Integer literal magnitude (negation folds into the sign bound).
        fn int_mag(e: &Expr) -> Option<(u64, bool)> {
            match &e.kind {
                ExprKind::Int(v) if *v >= 0 => Some((*v as u64, false)),
                ExprKind::Unary {
                    op: UnOp::Neg,
                    expr,
                } if matches!(&expr.kind, ExprKind::Int(v) if *v >= 0) => {
                    if let ExprKind::Int(v) = &expr.kind {
                        Some((*v as u64, true))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        fn is_float_lit(e: &Expr) -> bool {
            matches!(&e.kind, ExprKind::Float(_))
                || matches!(
                    &e.kind,
                    ExprKind::Unary { op: UnOp::Neg, expr } if matches!(&expr.kind, ExprKind::Float(_))
                )
        }
        const TWO53: u64 = 9007199254740992;
        // (literal side, target side): magnitude bound or exact-kind rule.
        if let Some((m, neg)) = lhs.and_then(int_mag) {
            let ok = match rt {
                Ty::Int32 => m <= if neg { 2147483648 } else { 2147483647 },
                Ty::Int64 => true,
                Ty::Float64 => m <= TWO53,
                _ => false,
            };
            if ok && matches!(rt, Ty::Int32 | Ty::Int64 | Ty::Float64) {
                self.set_dim(lhs.map(|e| e.id).unwrap(), rd.clone());
                return Some((rt.clone(), rd.clone()));
            }
        }
        if let Some((m, neg)) = rhs.and_then(int_mag) {
            let ok = match lt {
                Ty::Int32 => m <= if neg { 2147483648 } else { 2147483647 },
                Ty::Int64 => true,
                Ty::Float64 => m <= TWO53,
                _ => false,
            };
            if ok && matches!(lt, Ty::Int32 | Ty::Int64 | Ty::Float64) {
                self.set_dim(rhs.map(|e| e.id).unwrap(), ld.clone());
                return Some((lt.clone(), ld.clone()));
            }
        }
        if *rt == Ty::Float64 && lhs.map(is_float_lit).unwrap_or(false) {
            self.set_dim(lhs.map(|e| e.id).unwrap(), rd.clone());
            return Some((Ty::Float64, rd.clone()));
        }
        if *lt == Ty::Float64 && rhs.map(is_float_lit).unwrap_or(false) {
            self.set_dim(rhs.map(|e| e.id).unwrap(), ld.clone());
            return Some((Ty::Float64, ld.clone()));
        }
        None
    }

    fn check_binary(&mut self, b: BinCheck<'_>) -> Ty {
        let id = b.id;
        let span = b.span;
        let op = b.op;
        let (lt, rt, ld, rd, lhs, rhs) = (b.lt, b.rt, b.ld, b.rd, b.lhs, b.rhs);
        // Poison from an already-reported error stays silent (no cascades);
        // the Error result propagates structurally via the clones below.
        if ty_has_error(lt) || ty_has_error(rt) {
            return Ty::Error;
        }
        // Dimension agreement for numeric operands (scales convert
        // silently at codegen; vectors must match or this is E0201).
        // A dimensionless *literal* side pins to the other side
        // (untyped constants coerce); dimensionless variables do not.
        let mut same_dim = |a: &Dim, b: &Dim| {
            if !a.same_dim(b) {
                self.err(
                    "E0201",
                    span,
                    format!(
                        "operator needs equal dimensions, found {} and {}",
                        a.display(),
                        b.display()
                    ),
                    Some("dimensions must agree; convert explicitly".into()),
                );
                false
            } else {
                true
            }
        };
        match op {
            BinOp::Add if *lt == Ty::Str && *rt == Ty::Str => {
                self.check_alloc_effect(span, "string concatenation");
                self.set_dim(id, Dim::dimensionless());
                Ty::Str
            }
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div
                if lt == rt && is_simd(lt) =>
            {
                self.set_dim(id, Dim::dimensionless());
                lt.clone()
            }
            BinOp::Add | BinOp::Sub | BinOp::Rem => {
                if lt == rt && matches!(lt, Ty::Int32 | Ty::Int64 | Ty::Float64) {
                    let result = if ld.same_dim(rd) {
                        if lhs.map(Self::is_dimless_literal).unwrap_or(false) {
                            self.pin_literal_dim(lhs, rd);
                            rd.clone()
                        } else if rhs.map(Self::is_dimless_literal).unwrap_or(false) {
                            self.pin_literal_dim(rhs, ld);
                            ld.clone()
                        } else {
                            ld.clone()
                        }
                    } else if lhs.map(Self::is_dimless_literal).unwrap_or(false) {
                        self.set_dim(lhs.map(|e| e.id).unwrap_or(id), rd.clone());
                        rd.clone()
                    } else if rhs.map(Self::is_dimless_literal).unwrap_or(false) {
                        self.set_dim(rhs.map(|e| e.id).unwrap_or(id), ld.clone());
                        ld.clone()
                    } else {
                        same_dim(ld, rd);
                        ld.clone()
                    };
                    self.set_dim(id, result);
                    lt.clone()
                } else if let Some((ut, ud)) = self.pin_literal(lt, rt, lhs, rhs, ld, rd) {
                    self.set_dim(id, ud);
                    ut
                } else {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "operator needs two equal numeric types, found {} and {}",
                            lt.name(),
                            rt.name()
                        ),
                        Some(
                            "convert explicitly; Cremona has no implicit numeric conversions (unsuffixed literals adopt Int32/Int64/Float64 sides when exact)".into(),
                        ),
                    );
                    lt.clone()
                }
            }
            BinOp::Mul | BinOp::Div => {
                if lt == rt && matches!(lt, Ty::Int32 | Ty::Int64 | Ty::Float64) {
                    // Dimensions compose (`m/s * s` is `m`).
                    let d = if op == BinOp::Mul {
                        ld.mul(rd)
                    } else {
                        ld.div(rd)
                    };
                    self.set_dim(id, d);
                    lt.clone()
                } else if let Some((ut, ud)) = self.pin_literal(lt, rt, lhs, rhs, ld, rd) {
                    self.set_dim(id, ud);
                    ut
                } else {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "operator needs two equal numeric types, found {} and {}",
                            lt.name(),
                            rt.name()
                        ),
                        Some(
                            "convert explicitly; Cremona has no implicit numeric conversions".into(),
                        ),
                    );
                    lt.clone()
                }
            }
            BinOp::Eq | BinOp::Ne => {
                if lt == rt
                    && (matches!(lt, Ty::Int32 | Ty::Int64 | Ty::Float64 | Ty::Bool | Ty::Str)
                        || matches!(lt, Ty::Generic { base, .. } if bounded_str_cap(base).is_some()))
                {
                    // Quantities compare only within one dimension;
                    // dimensionless literals pin to the other side.
                    if matches!(lt, Ty::Int32 | Ty::Int64 | Ty::Float64) {
                        if lhs.map(Self::is_dimless_literal).unwrap_or(false) {
                            self.pin_literal_dim(lhs, rd);
                        } else if rhs.map(Self::is_dimless_literal).unwrap_or(false) {
                            self.pin_literal_dim(rhs, ld);
                        } else if !ld.same_dim(rd) {
                            same_dim(ld, rd);
                        }
                    }
                    Ty::Bool
                } else if matches!(&lt, Ty::Generic { base, args } if base == "Missing" && args.len() == 1)
                    && lt == rt
                    && matches!(
                        &lt,
                        Ty::Generic { args, .. }
                            if matches!(&args[0], Ty::Int32 | Ty::Int64 | Ty::Float64 | Ty::Bool | Ty::Str)
                    )
                {
                    // `Missing == Missing` is true (unlike NaN); two
                    // `Present` values compare payloads with `==`, so NaN
                    // payloads stay unequal. Tags decide first.
                    Ty::Bool
                } else {
                    self.err(
                        "E0201",
                        span,
                        format!("cannot compare {} with {}", lt.name(), rt.name()),
                        None,
                    );
                    Ty::Bool
                }
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                if lt == rt && matches!(lt, Ty::Int32 | Ty::Int64 | Ty::Float64) {
                    if lhs.map(Self::is_dimless_literal).unwrap_or(false) {
                        self.pin_literal_dim(lhs, rd);
                    } else if rhs.map(Self::is_dimless_literal).unwrap_or(false) {
                        self.pin_literal_dim(rhs, ld);
                    } else if !ld.same_dim(rd) {
                        same_dim(ld, rd);
                    }
                    Ty::Bool
                } else {
                    self.err(
                        "E0201",
                        span,
                        format!(
                            "ordered comparison needs two equal numeric types, found {} and {}",
                            lt.name(),
                            rt.name()
                        ),
                        None,
                    );
                    Ty::Bool
                }
            }
            BinOp::And | BinOp::Or => {
                if *lt == Ty::Bool && *rt == Ty::Bool {
                    Ty::Bool
                } else {
                    self.err(
                        "E0201",
                        span,
                        "logical operators need `Bool` operands",
                        None,
                    );
                    Ty::Bool
                }
            }
        }
    }

    fn insert(&mut self, id: NodeId, ty: Ty) -> Ty {
        self.types.insert(id, ty.clone());
        ty
    }

    /// Resolve an optional `@unit` annotation (dimensionless default).
    /// Unknown unit names are E0401; evaluation is total otherwise.
    fn eval_unit(&mut self, unit: &Option<UnitExpr>) -> Dim {
        match unit {
            None => Dim::dimensionless(),
            Some(u) => {
                let d = self.eval_unit_expr(u);
                self.note_non_si(&d, u);
                d
            }
        }
    }

    /// I0001: a non-SI unit annotation still compiles, but suggest the
    /// SI equivalent when the dimension has one. Never promoted by
    /// `mode exp` (info channel, not warnings).
    fn note_non_si(&mut self, dim: &Dim, u: &UnitExpr) {
        if dim.si {
            return;
        }
        let Some(si) = crate::units::si_equivalent(dim) else {
            return;
        };
        fn first_span(u: &UnitExpr) -> Span {
            match u {
                UnitExpr::Name(_, sp) => *sp,
                UnitExpr::Mul(a, _) | UnitExpr::Div(a, _) => first_span(a),
                UnitExpr::Pow(a, _) => first_span(a),
            }
        }
        self.info(
            "I0001",
            first_span(u),
            format!(
                "non-SI unit `{}` ({}); consider the SI `{}`",
                dim.repr, dim.culture, si
            ),
        );
    }

    /// Resolve a unit expression (unknown names are E0401).
    fn eval_unit_expr(&mut self, u: &UnitExpr) -> Dim {
        match crate::units::eval(u) {
            Ok(d) => d,
            Err((sp, msg)) => {
                self.err(
                    "E0401",
                    sp,
                    msg,
                    Some("see `std.units` for the known units".into()),
                );
                Dim::dimensionless()
            }
        }
    }

    /// Dimension of an expression (dimensionless when unrecorded).
    fn dim_of(&self, id: NodeId) -> Dim {
        self.dims
            .get(&id)
            .cloned()
            .unwrap_or_else(Dim::dimensionless)
    }

    /// Record one parameter dimension (called in signature order).
    fn param_dim_push(&mut self, fid: NodeId, dim: Dim) {
        self.param_dims.entry(fid).or_default().push(dim);
    }

    /// Whether an expression is a bare numeric literal (optionally
    /// negated): untyped constants coerce to any dimension, Go/Rust-style.
    /// Only syntactic literals qualify; dimensionless *variables* do not.
    fn is_dimless_literal(e: &Expr) -> bool {
        matches!(&e.kind, ExprKind::Int(_) | ExprKind::Float(_))
            || matches!(
                &e.kind,
                ExprKind::Unary {
                    op: UnOp::Neg,
                    expr,
                } if matches!(&expr.kind, ExprKind::Int(_) | ExprKind::Float(_))
            )
    }

    /// Record an expression's dimension.
    fn set_dim(&mut self, id: NodeId, dim: Dim) {
        self.dims.insert(id, dim);
    }

    /// Check expression `e` against declared dimension `want`: literals pin
    /// silently, same vectors pass, anything else is E0201 at `span`.
    /// Pin a dimensionless literal operand to `want`'s scale/offset.
    /// Needed for scaled dimensionless units (percent, deg, ppm),
    /// whose exponent vector equals the literal's, so same-dimension
    /// checks alone would leave the literal at scale 1.
    fn pin_literal_dim(&mut self, lit: Option<&Expr>, want: &Dim) {
        if let Some(e) = lit {
            if Self::is_dimless_literal(e) {
                let have = self.dim_of(e.id);
                if want.scale != have.scale || want.offset != have.offset {
                    self.set_dim(e.id, want.clone());
                }
            }
        }
    }

    fn unify_dim(&mut self, e: &Expr, want: &Dim, span: Span, ctx: &str) {
        let have = self.dim_of(e.id);
        if want.same_dim(&have) {
            // Scaled dimensionless units (percent, deg): a literal must
            // pin to the target scale, or codegen converts it from 1.
            if Self::is_dimless_literal(e)
                && (want.scale != have.scale || want.offset != have.offset)
            {
                self.set_dim(e.id, want.clone());
            }
            return;
        }
        if Self::is_dimless_literal(e) {
            self.set_dim(e.id, want.clone());
            return;
        }
        self.err(
            "E0201",
            span,
            format!(
                "{}: dimension {} does not match {}",
                ctx,
                have.display(),
                want.display()
            ),
            Some("dimensions must agree; convert explicitly".into()),
        );
    }
}

/// D3 conversion table: int<->int (wrap), int<->Float64, Float64->int (saturate).
/// Everything involving Bool/String/Unit is rejected.
fn can_cast(from: &Ty, to: &Ty) -> bool {
    use Ty::*;
    if from == to {
        return true;
    }
    matches!(
        (from, to),
        (Int32, Int64)
            | (Int32, Float64)
            | (Int64, Int32)
            | (Int64, Float64)
            | (Float64, Int32)
            | (Float64, Int64)
    )
}
