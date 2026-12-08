//! Static linter (`cremona lint`) inspired by luacheck.
//!
//! Checks:
//! - L001: unused `import`
//! - L002: unused local `var` or function parameter (unless prefixed with `_`)
//! - L003: variable shadowing in nested scopes (unless prefixed with `_`)
//! - L004: unreachable code after `return` / `break` / `continue`
//! - L005: overly long function (> 80 statements)

use std::collections::HashSet;

use crate::ast::*;
use crate::source::Span;

#[derive(Debug, Clone)]
pub struct LintWarning {
    pub code: &'static str,
    pub span: Span,
    pub message: String,
}

/// Run all lint rules on a parsed `Program`.
pub fn lint_program(prog: &Program) -> Vec<LintWarning> {
    let mut warnings = Vec::new();

    // Collect all referenced names in the entire program for L001 (unused imports).
    let mut global_refs = HashSet::new();
    for g in &prog.globals {
        collect_ty_refs(&g.ty, &mut global_refs);
        collect_expr_refs(&g.init, &mut global_refs);
    }
    for s in &prog.structs {
        match &s.kind {
            StructKind::Named(fields) => {
                for f in fields {
                    collect_ty_refs(&f.ty, &mut global_refs);
                }
            }
            StructKind::Tuple(tys) => {
                for t in tys {
                    collect_ty_refs(t, &mut global_refs);
                }
            }
            StructKind::Unit => {}
        }
    }
    for e in &prog.enums {
        for v in &e.variants {
            for t in &v.payload {
                collect_ty_refs(t, &mut global_refs);
            }
        }
    }
    for f in &prog.funs {
        for p in &f.params {
            collect_ty_refs(&p.ty, &mut global_refs);
        }
        collect_ty_refs(&f.ret, &mut global_refs);
        collect_block_refs(&f.body, &mut global_refs);
    }
    for st in &prog.top {
        collect_stmt_refs(st, &mut global_refs);
    }

    for imp in &prog.imports {
        for item in &imp.items {
            let local = item.local();
            if !local.starts_with('_') && !global_refs.contains(local) {
                warnings.push(LintWarning {
                    code: "L001",
                    span: item.span,
                    message: format!("unused import `{}`", local),
                });
            }
        }
    }

    // Per-function checks (L002, L003, L004, L005).
    for f in &prog.funs {
        let stmt_count = count_stmts_block(&f.body);
        if stmt_count > 80 {
            warnings.push(LintWarning {
                code: "L005",
                span: f.name_span,
                message: format!(
                    "function `{}` has {} statements (limit 80)",
                    f.name, stmt_count
                ),
            });
        }
        let mut scopes: Vec<Vec<(String, Span)>> = vec![Vec::new()];
        let mut used = HashSet::new();
        for p in &f.params {
            if !p.name.starts_with('_') {
                scopes[0].push((p.name.clone(), p.span));
            }
        }
        lint_block(&f.body, &mut scopes, &mut used, &mut warnings);
        for (name, span) in &scopes[0] {
            if !used.contains(name) {
                warnings.push(LintWarning {
                    code: "L002",
                    span: *span,
                    message: format!("unused parameter `{}` in `{}`", name, f.name),
                });
            }
        }
    }

    // Top-level script statements (L002, L003, L004).
    if !prog.top.is_empty() {
        let mut scopes: Vec<Vec<(String, Span)>> = vec![Vec::new()];
        let mut used = HashSet::new();
        lint_stmts(&prog.top, None, &mut scopes, &mut used, &mut warnings);
        for (name, span) in &scopes[0] {
            if !used.contains(name) {
                warnings.push(LintWarning {
                    code: "L002",
                    span: *span,
                    message: format!("unused variable `{}`", name),
                });
            }
        }
    }

    warnings
}

fn declare_var(
    name: &str,
    span: Span,
    scopes: &mut Vec<Vec<(String, Span)>>,
    warnings: &mut Vec<LintWarning>,
) {
    if name.starts_with('_') {
        return;
    }
    // Check outer scopes for shadowing (L003).
    if scopes.len() > 1 {
        let mut shadowed = false;
        for outer in &scopes[..scopes.len() - 1] {
            if outer.iter().any(|(n, _)| n == name) {
                shadowed = true;
                break;
            }
        }
        if shadowed {
            warnings.push(LintWarning {
                code: "L003",
                span,
                message: format!("variable `{}` shadows an outer binding", name),
            });
        }
    }
    if let Some(cur) = scopes.last_mut() {
        cur.push((name.to_string(), span));
    }
}

fn is_diverging_stmt(st: &Stmt) -> bool {
    matches!(
        st,
        Stmt::Return { .. } | Stmt::Break { .. } | Stmt::Continue { .. }
    )
}

fn lint_block(
    b: &Block,
    scopes: &mut Vec<Vec<(String, Span)>>,
    used: &mut HashSet<String>,
    warnings: &mut Vec<LintWarning>,
) {
    scopes.push(Vec::new());
    lint_stmts(&b.stmts, b.tail.as_deref(), scopes, used, warnings);
    if let Some(top) = scopes.pop() {
        for (name, span) in top {
            if !used.contains(&name) {
                warnings.push(LintWarning {
                    code: "L002",
                    span,
                    message: format!("unused variable `{}`", name),
                });
            }
        }
    }
}

fn lint_stmts(
    stmts: &[Stmt],
    tail: Option<&Expr>,
    scopes: &mut Vec<Vec<(String, Span)>>,
    used: &mut HashSet<String>,
    warnings: &mut Vec<LintWarning>,
) {
    let mut terminated = false;
    for st in stmts {
        if terminated {
            warnings.push(LintWarning {
                code: "L004",
                span: stmt_span(st),
                message: "unreachable code after control-flow exit".to_string(),
            });
            break;
        }
        lint_stmt(st, scopes, used, warnings);
        if is_diverging_stmt(st) {
            terminated = true;
        }
    }
    if let Some(t) = tail {
        if terminated {
            warnings.push(LintWarning {
                code: "L004",
                span: t.span,
                message: "unreachable tail expression after control-flow exit".to_string(),
            });
        } else {
            lint_expr(t, scopes, used, warnings);
        }
    }
}

fn lint_stmt(
    st: &Stmt,
    scopes: &mut Vec<Vec<(String, Span)>>,
    used: &mut HashSet<String>,
    warnings: &mut Vec<LintWarning>,
) {
    match st {
        Stmt::Var {
            name,
            name_span,
            init,
            ..
        } => {
            lint_expr(init, scopes, used, warnings);
            declare_var(name, *name_span, scopes, warnings);
        }
        Stmt::Expr { expr, .. } => lint_expr(expr, scopes, used, warnings),
        Stmt::If {
            cond,
            then_b,
            else_b,
            ..
        } => {
            lint_expr(cond, scopes, used, warnings);
            lint_block(then_b, scopes, used, warnings);
            if let Some(eb) = else_b {
                lint_block(eb, scopes, used, warnings);
            }
        }
        Stmt::Match {
            scrutinee, arms, ..
        } => {
            lint_expr(scrutinee, scopes, used, warnings);
            for arm in arms {
                scopes.push(Vec::new());
                collect_pat_binds(&arm.pat, scopes, warnings);
                if let Some(g) = &arm.guard {
                    lint_expr(g, scopes, used, warnings);
                }
                lint_stmts(&arm.body.stmts, arm.body.tail.as_deref(), scopes, used, warnings);
                let _ = scopes.pop();
            }
        }
        Stmt::LetElse {
            scrutinee,
            pat,
            else_b,
            ..
        } => {
            lint_expr(scrutinee, scopes, used, warnings);
            lint_block(else_b, scopes, used, warnings);
            collect_pat_binds(pat, scopes, warnings);
        }
        Stmt::While { cond, body, .. } => {
            lint_expr(cond, scopes, used, warnings);
            lint_block(body, scopes, used, warnings);
        }
        Stmt::For {
            var,
            var_span,
            iter,
            body,
            ..
        } => {
            match iter {
                ForIter::Range { lo, hi, .. } => {
                    lint_expr(lo, scopes, used, warnings);
                    lint_expr(hi, scopes, used, warnings);
                }
                ForIter::Each { vec } => lint_expr(vec, scopes, used, warnings),
            }
            scopes.push(Vec::new());
            declare_var(var, *var_span, scopes, warnings);
            lint_stmts(&body.stmts, body.tail.as_deref(), scopes, used, warnings);
            let _ = scopes.pop();
        }
        Stmt::Loop { body, .. } => lint_block(body, scopes, used, warnings),
        Stmt::Break { value, .. } | Stmt::Return { value, .. } => {
            if let Some(v) = value {
                lint_expr(v, scopes, used, warnings);
            }
        }
        Stmt::Continue { .. } => {}
    }
}

fn collect_pat_binds(
    pat: &Pat,
    scopes: &mut Vec<Vec<(String, Span)>>,
    warnings: &mut Vec<LintWarning>,
) {
    match pat {
        Pat::Bind(name, span) => declare_var(name, *span, scopes, warnings),
        Pat::Variant { sub, .. } | Pat::Or(sub) => {
            for p in sub {
                collect_pat_binds(p, scopes, warnings);
            }
        }
        Pat::Struct { fields, .. } => {
            for (fname, sub) in fields {
                if let Some(p) = sub {
                    collect_pat_binds(p, scopes, warnings);
                } else {
                    declare_var(fname, Span::new(0, 0), scopes, warnings);
                }
            }
        }
        _ => {}
    }
}

fn lint_expr(
    e: &Expr,
    scopes: &mut Vec<Vec<(String, Span)>>,
    used: &mut HashSet<String>,
    warnings: &mut Vec<LintWarning>,
) {
    match &e.kind {
        ExprKind::Var(n) => {
            used.insert(n.clone());
        }
        ExprKind::Call { args, .. } => {
            for a in args {
                lint_expr(a, scopes, used, warnings);
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            lint_expr(lhs, scopes, used, warnings);
            lint_expr(rhs, scopes, used, warnings);
        }
        ExprKind::Unary { expr, .. }
        | ExprKind::Try { expr }
        | ExprKind::Cast { expr, .. }
        | ExprKind::AsUnit { expr, .. }
        | ExprKind::AddrOf { expr, .. }
        | ExprKind::RawAddrOf { expr }
        | ExprKind::Field { base: expr, .. }
        | ExprKind::OptField { base: expr, .. }
        | ExprKind::VecRepeat { value: expr, .. } => lint_expr(expr, scopes, used, warnings),
        ExprKind::Assign { target, value, .. } => {
            mark_place_used(target, scopes, used, warnings);
            lint_expr(value, scopes, used, warnings);
        }
        ExprKind::If {
            cond,
            then_b,
            else_b,
        } => {
            lint_expr(cond, scopes, used, warnings);
            lint_block(then_b, scopes, used, warnings);
            if let Some(eb) = else_b {
                lint_block(eb, scopes, used, warnings);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            lint_expr(scrutinee, scopes, used, warnings);
            for arm in arms {
                scopes.push(Vec::new());
                collect_pat_binds(&arm.pat, scopes, warnings);
                if let Some(g) = &arm.guard {
                    lint_expr(g, scopes, used, warnings);
                }
                lint_stmts(&arm.body.stmts, arm.body.tail.as_deref(), scopes, used, warnings);
                let _ = scopes.pop();
            }
        }
        ExprKind::Loop { body } => lint_block(body, scopes, used, warnings),
        ExprKind::Block(body) => lint_block(body, scopes, used, warnings),
        ExprKind::StructLit { fields, .. } => {
            for (_, _, ex) in fields {
                lint_expr(ex, scopes, used, warnings);
            }
        }
        ExprKind::VecMacro { elems } | ExprKind::Variant { args: elems, .. } => {
            for ex in elems {
                lint_expr(ex, scopes, used, warnings);
            }
        }
        ExprKind::AssocCall(ac) => {
            for a in &ac.args {
                lint_expr(a, scopes, used, warnings);
            }
        }
        ExprKind::Method { receiver, args, .. } => {
            lint_expr(receiver, scopes, used, warnings);
            for a in args {
                lint_expr(a, scopes, used, warnings);
            }
        }
        ExprKind::Index { base, indices } => {
            lint_expr(base, scopes, used, warnings);
            for idx in indices {
                lint_expr(idx, scopes, used, warnings);
            }
        }
        ExprKind::UnsafeBlock { body, .. } => lint_block(body, scopes, used, warnings),
        ExprKind::InlineForeign(f) => {
            for a in &f.args {
                lint_expr(&a.expr, scopes, used, warnings);
            }
        }
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Bool(_)
        | ExprKind::Str(_)
        | ExprKind::InlineAsm(_) => {}
    }
}

fn mark_place_used(
    p: &Place,
    scopes: &mut Vec<Vec<(String, Span)>>,
    used: &mut HashSet<String>,
    warnings: &mut Vec<LintWarning>,
) {
    match p {
        Place::Var(n, _) => {
            used.insert(n.clone());
        }
        Place::Field { base, .. } => mark_place_used(base, scopes, used, warnings),
        Place::Deref { inner, .. } => mark_place_used(inner, scopes, used, warnings),
        Place::Index { base, indices, .. } => {
            mark_place_used(base, scopes, used, warnings);
            for idx in indices {
                lint_expr(idx, scopes, used, warnings);
            }
        }
    }
}

fn count_stmts_block(b: &Block) -> usize {
    let mut n = b.stmts.len();
    for st in &b.stmts {
        n += match st {
            Stmt::If { then_b, else_b, .. } => {
                count_stmts_block(then_b) + else_b.as_ref().map_or(0, |e| count_stmts_block(e))
            }
            Stmt::While { body, .. } | Stmt::For { body, .. } | Stmt::Loop { body, .. } => {
                count_stmts_block(body)
            }
            Stmt::Match { arms, .. } => arms.iter().map(|a| count_stmts_block(&a.body)).sum(),
            _ => 0,
        };
    }
    n
}

fn collect_ty_refs(ty: &Ty, out: &mut HashSet<String>) {
    match ty {
        Ty::Named(n) | Ty::Struct(n) | Ty::Enum(n) => {
            out.insert(n.clone());
        }
        Ty::Generic { base, args } => {
            out.insert(base.clone());
            for a in args {
                collect_ty_refs(a, out);
            }
        }
        Ty::Reference { inner, .. } | Ty::Pointer { inner } => collect_ty_refs(inner, out),
        _ => {}
    }
}

fn collect_block_refs(b: &Block, out: &mut HashSet<String>) {
    for st in &b.stmts {
        collect_stmt_refs(st, out);
    }
    if let Some(t) = &b.tail {
        collect_expr_refs(t, out);
    }
}

fn collect_stmt_refs(st: &Stmt, out: &mut HashSet<String>) {
    match st {
        Stmt::Var { ty, init, .. } => {
            if let Some(t) = ty {
                collect_ty_refs(t, out);
            }
            collect_expr_refs(init, out);
        }
        Stmt::Expr { expr, .. } => collect_expr_refs(expr, out),
        Stmt::If {
            cond,
            then_b,
            else_b,
            ..
        } => {
            collect_expr_refs(cond, out);
            collect_block_refs(then_b, out);
            if let Some(eb) = else_b {
                collect_block_refs(eb, out);
            }
        }
        Stmt::Match {
            scrutinee, arms, ..
        } => {
            collect_expr_refs(scrutinee, out);
            for arm in arms {
                collect_pat_refs(&arm.pat, out);
                if let Some(g) = &arm.guard {
                    collect_expr_refs(g, out);
                }
                collect_block_refs(&arm.body, out);
            }
        }
        Stmt::LetElse {
            scrutinee,
            pat,
            else_b,
            ..
        } => {
            collect_expr_refs(scrutinee, out);
            collect_pat_refs(pat, out);
            collect_block_refs(else_b, out);
        }
        Stmt::While { cond, body, .. } => {
            collect_expr_refs(cond, out);
            collect_block_refs(body, out);
        }
        Stmt::For { iter, body, .. } => {
            match iter {
                ForIter::Range { lo, hi, .. } => {
                    collect_expr_refs(lo, out);
                    collect_expr_refs(hi, out);
                }
                ForIter::Each { vec } => collect_expr_refs(vec, out),
            }
            collect_block_refs(body, out);
        }
        Stmt::Loop { body, .. } => collect_block_refs(body, out),
        Stmt::Break { value, .. } | Stmt::Return { value, .. } => {
            if let Some(v) = value {
                collect_expr_refs(v, out);
            }
        }
        Stmt::Continue { .. } => {}
    }
}

fn collect_pat_refs(pat: &Pat, out: &mut HashSet<String>) {
    match pat {
        Pat::Variant { ty, variant, sub, .. } => {
            if let Some(t) = ty {
                out.insert(t.clone());
            }
            out.insert(variant.clone());
            for p in sub {
                collect_pat_refs(p, out);
            }
        }
        Pat::Struct { name, fields } => {
            out.insert(name.clone());
            for (_, sub) in fields {
                if let Some(p) = sub {
                    collect_pat_refs(p, out);
                }
            }
        }
        Pat::Or(sub) => {
            for p in sub {
                collect_pat_refs(p, out);
            }
        }
        _ => {}
    }
}

fn collect_expr_refs(e: &Expr, out: &mut HashSet<String>) {
    match &e.kind {
        ExprKind::Var(n) => {
            out.insert(n.clone());
        }
        ExprKind::Call { name, args } => {
            out.insert(name.clone());
            for a in args {
                collect_expr_refs(a, out);
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            collect_expr_refs(lhs, out);
            collect_expr_refs(rhs, out);
        }
        ExprKind::Unary { expr, .. }
        | ExprKind::Try { expr }
        | ExprKind::Cast { expr, .. }
        | ExprKind::AsUnit { expr, .. }
        | ExprKind::AddrOf { expr, .. }
        | ExprKind::RawAddrOf { expr }
        | ExprKind::Field { base: expr, .. }
        | ExprKind::OptField { base: expr, .. }
        | ExprKind::VecRepeat { value: expr, .. } => collect_expr_refs(expr, out),
        ExprKind::Assign { target, value, .. } => {
            collect_place_refs(target, out);
            collect_expr_refs(value, out);
        }
        ExprKind::If {
            cond,
            then_b,
            else_b,
        } => {
            collect_expr_refs(cond, out);
            collect_block_refs(then_b, out);
            if let Some(eb) = else_b {
                collect_block_refs(eb, out);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_expr_refs(scrutinee, out);
            for arm in arms {
                collect_pat_refs(&arm.pat, out);
                if let Some(g) = &arm.guard {
                    collect_expr_refs(g, out);
                }
                collect_block_refs(&arm.body, out);
            }
        }
        ExprKind::Loop { body } => collect_block_refs(body, out),
        ExprKind::Block(body) => collect_block_refs(body, out),
        ExprKind::StructLit { name, fields, .. } => {
            out.insert(name.clone());
            for (_, _, ex) in fields {
                collect_expr_refs(ex, out);
            }
        }
        ExprKind::VecMacro { elems } => {
            for ex in elems {
                collect_expr_refs(ex, out);
            }
        }
        ExprKind::Variant { ty, args, .. } => {
            out.insert(ty.clone());
            for a in args {
                collect_expr_refs(a, out);
            }
        }
        ExprKind::AssocCall(ac) => {
            out.insert(ac.base.clone());
            for a in &ac.args {
                collect_expr_refs(a, out);
            }
        }
        ExprKind::Method { receiver, args, .. } => {
            collect_expr_refs(receiver, out);
            for a in args {
                collect_expr_refs(a, out);
            }
        }
        ExprKind::Index { base, indices } => {
            collect_expr_refs(base, out);
            for idx in indices {
                collect_expr_refs(idx, out);
            }
        }
        ExprKind::UnsafeBlock { body, .. } => collect_block_refs(body, out),
        ExprKind::InlineForeign(f) => {
            for a in &f.args {
                collect_expr_refs(&a.expr, out);
            }
        }
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Bool(_)
        | ExprKind::Str(_)
        | ExprKind::InlineAsm(_) => {}
    }
}

fn collect_place_refs(p: &Place, out: &mut HashSet<String>) {
    match p {
        Place::Var(n, _) => {
            out.insert(n.clone());
        }
        Place::Field { base, .. } => collect_place_refs(base, out),
        Place::Deref { inner, .. } => collect_place_refs(inner, out),
        Place::Index { base, indices, .. } => {
            collect_place_refs(base, out);
            for idx in indices {
                collect_expr_refs(idx, out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::parse_unit;
    use crate::source::Source;

    fn lint_src(src: &str) -> Vec<LintWarning> {
        let source = Source::new("test.cremona".to_string(), src.to_string());
        let prog = parse_unit(&source).expect("parse");
        lint_program(&prog)
    }

    #[test]
    fn detects_unused_import_var_shadow_and_unreachable() {
        let src = r#"
import std::math::sqrt;
fun demo(unused_param: Int64): Int64 {
    var x = 1;
    var unused_local = 2;
    if (true) {
        var x = 3;
        println(x);
    }
    return 0;
    println("dead");
}
"#;
        let ws = lint_src(src);
        let codes: Vec<&str> = ws.iter().map(|w| w.code).collect();
        assert!(codes.contains(&"L001"), "expected L001 in {:?}", codes);
        assert!(codes.contains(&"L002"), "expected L002 in {:?}", codes);
        assert!(codes.contains(&"L003"), "expected L003 in {:?}", codes);
        assert!(codes.contains(&"L004"), "expected L004 in {:?}", codes);
    }

    #[test]
    fn clean_program_has_zero_lints() {
        let src = r#"
fun add_one(n: Int64): Int64 {
    var _ignored = 0;
    return n + 1;
}
"#;
        let ws = lint_src(src);
        assert!(ws.is_empty(), "expected no lints, got {:?}", ws);
    }
}
