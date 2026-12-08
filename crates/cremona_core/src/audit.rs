//! Safety audit: find every `unsafe` construct in a checked program.
//!
//! The walk is deliberately independent of typechecking so the CLI
//! (`cremona unsafe-audit`) and `--deny-unsafe` share one traversal. Each
//! site records the required `safety "..."` clause (or `None` for the
//! deprecated bare form, which the parser reports as W1007).

use crate::ast::*;
use crate::diag::Diagnostic;
use crate::source::Span;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsafeKind {
    Block,
    Asm,
    InlineForeign,
    ForeignItem,
}

impl UnsafeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            UnsafeKind::Block => "unsafe block",
            UnsafeKind::Asm => "inline asm",
            UnsafeKind::InlineForeign => "inline foreign",
            UnsafeKind::ForeignItem => "foreign item",
        }
    }
}

#[derive(Debug, Clone)]
pub struct UnsafeSite {
    pub span: Span,
    pub kind: UnsafeKind,
    pub safety: Option<String>,
}

impl UnsafeSite {
    pub fn documented(&self) -> bool {
        self.safety.as_deref().is_some_and(|s| !s.trim().is_empty())
    }
}

/// Collect every `unsafe` construct in declaration and body order.
pub fn walk_program(prog: &Program) -> Vec<UnsafeSite> {
    let mut out = Vec::new();
    for g in &prog.globals {
        walk_expr(&g.init, &mut out);
    }
    for f in &prog.funs {
        walk_block(&f.body, &mut out);
    }
    for s in &prog.top {
        walk_stmt(s, &mut out);
    }
    for fi in &prog.foreign_items {
        out.push(UnsafeSite {
            span: fi.span,
            kind: UnsafeKind::ForeignItem,
            safety: fi.safety.clone(),
        });
    }
    out
}

/// One `E0012` per undocumented/denied site.
pub fn deny_diagnostics(sites: &[UnsafeSite]) -> Vec<Diagnostic> {
    sites
        .iter()
        .map(|s| {
            Diagnostic::error(
                "E0012",
                s.span,
                format!("{} is denied by `--deny-unsafe`", s.kind.as_str()),
            )
            .with_help(
                "move the operation behind an audited `std::` wrapper, or drop `--deny-unsafe`"
                    .to_string(),
            )
        })
        .collect()
}

fn walk_block(b: &Block, out: &mut Vec<UnsafeSite>) {
    for s in &b.stmts {
        walk_stmt(s, out);
    }
    if let Some(t) = &b.tail {
        walk_expr(t, out);
    }
}

fn walk_stmt(s: &Stmt, out: &mut Vec<UnsafeSite>) {
    match s {
        Stmt::Var { init, .. } => walk_expr(init, out),
        Stmt::Expr { expr, .. } => walk_expr(expr, out),
        Stmt::If {
            cond,
            then_b,
            else_b,
            ..
        } => {
            walk_expr(cond, out);
            walk_block(then_b, out);
            if let Some(b) = else_b {
                walk_block(b, out);
            }
        }
        Stmt::Match {
            scrutinee, arms, ..
        } => {
            walk_expr(scrutinee, out);
            for a in arms {
                if let Some(g) = &a.guard {
                    walk_expr(g, out);
                }
                walk_block(&a.body, out);
            }
        }
        Stmt::LetElse {
            scrutinee, else_b, ..
        } => {
            walk_expr(scrutinee, out);
            walk_block(else_b, out);
        }
        Stmt::While { cond, body, .. } => {
            walk_expr(cond, out);
            walk_block(body, out);
        }
        Stmt::For { iter, body, .. } => {
            match iter {
                ForIter::Range { lo, hi, .. } => {
                    walk_expr(lo, out);
                    walk_expr(hi, out);
                }
                ForIter::Each { vec } => walk_expr(vec, out),
            }
            walk_block(body, out);
        }
        Stmt::Loop { body, .. } => walk_block(body, out),
        Stmt::Break { value, .. } | Stmt::Return { value, .. } => {
            if let Some(v) = value {
                walk_expr(v, out);
            }
        }
        Stmt::Continue { .. } => {}
    }
}

fn walk_expr(e: &Expr, out: &mut Vec<UnsafeSite>) {
    match &e.kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Bool(_)
        | ExprKind::Str(_)
        | ExprKind::Var(_) => {}
        ExprKind::UnsafeBlock { body, safety } => {
            out.push(UnsafeSite {
                span: e.span,
                kind: UnsafeKind::Block,
                safety: safety.clone(),
            });
            walk_block(body, out);
        }
        ExprKind::InlineAsm(asm) => {
            out.push(UnsafeSite {
                span: e.span,
                kind: UnsafeKind::Asm,
                safety: asm.safety.clone(),
            });
            for op in &asm.operands {
                match op {
                    AsmOperand::Reg { expr, .. } => {
                        if let Some(x) = expr {
                            walk_expr(x, out);
                        }
                    }
                    AsmOperand::Const { expr, .. } => walk_expr(expr, out),
                }
            }
        }
        ExprKind::InlineForeign(f) => {
            out.push(UnsafeSite {
                span: e.span,
                kind: UnsafeKind::InlineForeign,
                safety: f.safety.clone(),
            });
            for a in &f.args {
                walk_expr(&a.expr, out);
            }
        }
        ExprKind::Call { args, .. } => {
            for a in args {
                walk_expr(a, out);
            }
        }
        ExprKind::AssocCall(c) => {
            for a in &c.args {
                walk_expr(a, out);
            }
        }
        ExprKind::Variant { args, .. } => {
            for a in args {
                walk_expr(a, out);
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            walk_expr(lhs, out);
            walk_expr(rhs, out);
        }
        ExprKind::Unary { expr, .. }
        | ExprKind::Try { expr }
        | ExprKind::Cast { expr, .. }
        | ExprKind::AsUnit { expr, .. }
        | ExprKind::AddrOf { expr, .. }
        | ExprKind::RawAddrOf { expr }
        | ExprKind::OptField { base: expr, .. } => walk_expr(expr, out),
        ExprKind::Field { base, .. } => walk_expr(base, out),
        ExprKind::Assign { target, value, .. } => {
            walk_place(target, out);
            walk_expr(value, out);
        }
        ExprKind::If {
            cond,
            then_b,
            else_b,
        } => {
            walk_expr(cond, out);
            walk_block(then_b, out);
            if let Some(b) = else_b {
                walk_block(b, out);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            walk_expr(scrutinee, out);
            for a in arms {
                if let Some(g) = &a.guard {
                    walk_expr(g, out);
                }
                walk_block(&a.body, out);
            }
        }
        ExprKind::Loop { body } => walk_block(body, out),
        ExprKind::Block(body) => walk_block(body, out),
        ExprKind::StructLit { fields, .. } => {
            for (_, _, v) in fields {
                walk_expr(v, out);
            }
        }
        ExprKind::VecMacro { elems } => {
            for v in elems {
                walk_expr(v, out);
            }
        }
        ExprKind::VecRepeat { value, .. } => walk_expr(value, out),
        ExprKind::Method { receiver, args, .. } => {
            walk_expr(receiver, out);
            for a in args {
                walk_expr(a, out);
            }
        }
        ExprKind::Index { base, indices } => {
            walk_expr(base, out);
            for i in indices {
                walk_expr(i, out);
            }
        }
    }
}

fn walk_place(p: &Place, out: &mut Vec<UnsafeSite>) {
    match p {
        Place::Var(_, _) => {}
        Place::Field { base, .. } | Place::Deref { inner: base, .. } => walk_place(base, out),
        Place::Index { base, indices, .. } => {
            walk_place(base, out);
            for i in indices {
                walk_expr(i, out);
            }
        }
    }
}
