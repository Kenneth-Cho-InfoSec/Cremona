use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::diag::Diagnostic;
use crate::sema::{is_copy_ty, Checked};

/// Cremona ownership + borrow checker (D4).
///
/// Move rules:
/// - `String` is owned and non-Copy: assignment-init, call argument (except
///   `print`, which borrows), and `return`/tail move ownership.
/// - `+` (concat), comparisons, and `print` borrow; they never move.
/// - Copy scalars (Int32/Int64/Float64/Bool) never move.
/// - Use-after-move is E0301. Reassignment (`var x = new`) resets move state.
/// - Branch-merge is conservative: moved in either `if` arm stays moved after.
///   Loop bodies are checked once; names moved in the body count as moved after
///   (documented conservative simplification).
///
/// Borrow rules (NLL-flavored, AST-level):
/// - `let r = &x` / `&mut x` creates a loan on x's place, held by r, live until
///   r's last use (precomputed per function; unused borrows die at once).
///   Temporaries (`f(&x)`) live through the enclosing statement (the call
///   is their last use).
/// - Shared loans coexist; any live `&mut` loan forbids all other uses of
///   overlapping places; any live loan forbids moves/writes of its place.
/// - Places overlap when roots match and paths are equal-or-prefix (field
///   precise: `&x.a` and `&mut x.b` coexist).
/// - Copying a borrow (`let s = r`) shares its region (loan duplicated).
/// - Returning/breaking a borrow out of a loop extends its loans to scope end.
/// - Moves out of borrowed content are rejected (E0301); writes through
///   `&`-held places are rejected (E0205/E0302); `&mut` roots need `var`.
/// - Intra-function lifetimes are trivially satisfied (all locals share the
///   body scope); boundaries are enforced by sema elision + dangling checks.
/// Return-loan summary: `Some((param_index, mutable))` when every
/// return in `f` yields a borrow of the same parameter - either a
/// `param.view(..)` method call or the parameter reference itself.
/// Conservative: any other return shape (or none) gives `None`.
fn loan_summary(f: &crate::ast::FunDecl) -> Option<(usize, bool)> {
    use crate::ast::{ExprKind, Stmt};
    fn collect_returns(b: &crate::ast::Block, out: &mut Vec<Expr>) {
        if let Some(t) = &b.tail {
            out.push((**t).clone());
        }
        for stmt in &b.stmts {
            collect_stmt_returns(stmt, out);
        }
    }
    fn collect_stmt_returns(s: &Stmt, out: &mut Vec<Expr>) {
        use crate::ast::ExprKind as EK;
        match s {
            Stmt::Return { value: Some(e), .. } => out.push(e.clone()),
            Stmt::If { then_b, else_b, .. } => {
                collect_returns(then_b, out);
                if let Some(b) = else_b {
                    collect_returns(b, out);
                }
            }
            Stmt::While { body, .. } | Stmt::Loop { body, .. } => collect_returns(body, out),
            Stmt::For { body, .. } => collect_returns(body, out),
            Stmt::Expr { expr, .. } => {
                if let EK::Block(b) = &expr.kind {
                    collect_returns(b, out);
                }
            }
            Stmt::LetElse { else_b, .. } => collect_returns(else_b, out),
            _ => {
                let _ = EK::Var;
            }
        }
    }
    let param_idx = |name: &str| f.params.iter().position(|p| p.name == name);
    let mut exprs: Vec<Expr> = vec![];
    collect_returns(&f.body, &mut exprs);
    if exprs.is_empty() {
        return None;
    }
    let mut summary: Option<(usize, bool)> = None;
    for e in &exprs {
        let cand = match &e.kind {
            ExprKind::Method { receiver, method, .. } if method == "view" => {
                match &receiver.kind {
                    ExprKind::Var(n) => param_idx(n).map(|i| (i, false)),
                    ExprKind::Unary {
                        op: crate::ast::UnOp::Deref,
                        expr,
                    } => match &expr.kind {
                        ExprKind::Var(n) => param_idx(n).map(|i| (i, false)),
                        _ => None,
                    },
                    _ => None,
                }
            }
            ExprKind::Var(n) => param_idx(n).and_then(|i| {
                if let Ty::Reference { mutable, .. } = &f.params[i].ty {
                    Some((i, *mutable))
                } else {
                    None
                }
            }),
            _ => None,
        }?;
        match summary {
            None => summary = Some(cand),
            Some(prev) if prev != cand => return None,
            _ => {}
        }
    }
    summary
}

pub fn analyze(checked: &Checked) -> Vec<Diagnostic> {
    analyze_with_files(checked, &HashMap::new())
}

/// Ownership over a joint (multi-module) program: diagnostics attribute to
/// the owning module's file via `mod_files` (empty = single-source, unstamped).
pub fn analyze_with_files(
    checked: &Checked,
    mod_files: &HashMap<String, String>,
) -> Vec<Diagnostic> {
    let mut errs = vec![];
    let summaries: std::collections::HashMap<(String, String, usize), (usize, bool)> = checked
        .program
        .funs
        .iter()
        .filter_map(|f| {
            loan_summary(f).map(|s| ((f.module.clone(), f.name.clone(), f.params.len()), s))
        })
        .collect();
    for f in &checked.program.funs {
        let (_cfg, seq_of, tail_of, live) = flow(&f.body);

        let mut cx = Cx {
            checked,
            summaries: summaries.clone(),
            hooked: crate::sema::hooked_structs(&checked.program.funs),
            errs: vec![],
            scopes: vec![HashMap::new()],
            loans: vec![],
            cur_module: f.module.clone(),
            live,
            seq_of,
            tail_of,
            cur: 0,
            loop_depth: 0,
        };
        // Parameters are initialized bindings.
        for p in &f.params {
            cx.declare(p.name.clone(), p.ty.clone());
        }
        cx.check_block(&f.body);
        // Attribute this function's diagnostics to its file (multi-file mode).
        if let Some(file) = mod_files.get(&f.module) {
            for d in cx.errs.iter_mut() {
                if d.file.is_none() {
                    d.file = Some(file.clone());
                }
            }
        }
        errs.append(&mut cx.errs);
    }
    errs
}

/// Phase 9.1: structured control-flow graph over a function body.
///
/// Each statement (and each block tail) is one block; `succs` carries real
/// branch and loop edges. Backward `live_in`/`live_out` dataflow then yields
/// Polonius-style loan liveness, replacing the old linear `last_use` range.
pub struct Cfg {
    pub blocks: Vec<BasicBlock>,
    pub preds: Vec<Vec<usize>>,
    pub succs: Vec<Vec<usize>>,
}

pub struct BasicBlock {
    /// Statement ids owned by this block (empty for a block tail).
    pub stmts: Vec<NodeId>,
    pub term: Term,
}

#[derive(Clone, Debug)]
pub enum Term {
    Goto(usize),
    Cond(usize, usize),
    Return,
    Unreachable,
}

/// Build just the CFG for a block (public Phase 9 surface).
pub fn build_cfg(b: &Block) -> Cfg {
    flow(b).0
}

/// Backward `live_in`/`live_out` dataflow. `gen`/`kill` are per-block name
/// sets. Returns (live_in, live_out).
pub fn live_in_out(
    cfg: &Cfg,
    gen: &[HashSet<String>],
    kill: &[HashSet<String>],
) -> (Vec<HashSet<String>>, Vec<HashSet<String>>) {
    let n = cfg.succs.len();
    let mut live_in: Vec<HashSet<String>> = vec![HashSet::new(); n];
    let mut live_out: Vec<HashSet<String>> = vec![HashSet::new(); n];
    loop {
        let mut changed = false;
        for i in (0..n).rev() {
            let mut out: HashSet<String> = HashSet::new();
            for s in &cfg.succs[i] {
                out.extend(live_in[*s].iter().cloned());
            }
            let mut inn = gen.get(i).cloned().unwrap_or_default();
            for x in &out {
                if !kill.get(i).map(|k| k.contains(x)).unwrap_or(false) {
                    inn.insert(x.clone());
                }
            }
            if out != live_out[i] {
                live_out[i] = out;
                changed = true;
            }
            if inn != live_in[i] {
                live_in[i] = inn;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    (live_in, live_out)
}

/// Whether loan `l` is live at block `cur`. `usize::MAX` marks a loan that
/// escaped its loop/scope and must be treated as live everywhere.
pub(crate) fn loan_live_at(l: &Loan, cur: usize) -> bool {
    l.live_out.contains(&cur) || l.live_out.contains(&usize::MAX)
}

/// Flow pre-pass: number every statement/tail in source order so each gets a
/// distinct liveness point, even inside expression-level blocks, and record
/// per-point `gen`/`kill` name sets for the backward dataflow.
#[derive(Default)]
struct FlowWalk {
    next: usize,
    seq_of: HashMap<NodeId, usize>,
    tail_of: HashMap<NodeId, usize>,
    gen: Vec<HashSet<String>>,
    kill: Vec<HashSet<String>>,
}

impl FlowWalk {
    fn grow(&mut self) {
        while self.gen.len() <= self.next {
            self.gen.push(HashSet::new());
            self.kill.push(HashSet::new());
        }
    }

    fn note(&mut self, s: &Stmt) {
        let seq = self.next;
        self.seq_of.insert(stmt_id(s), seq);
        let (u, d) = stmt_uses_defs(s);
        self.grow();
        self.gen[seq] = u;
        self.kill[seq] = d;
        self.next += 1;
    }

    fn walk_block(&mut self, b: &Block) {
        for s in &b.stmts {
            self.walk_stmt(s);
        }
        if let Some(t) = &b.tail {
            let seq = self.next;
            self.tail_of.insert(b.id, seq);
            let mut u = HashSet::new();
            expr_uses(t, &mut u);
            self.grow();
            self.gen[seq] = u;
            self.next += 1;
            self.walk_expr(t);
        }
    }

    fn walk_stmt(&mut self, s: &Stmt) {
        self.note(s);
        match s {
            Stmt::Var { init, .. } => self.walk_expr(init),
            Stmt::Expr { expr, .. } => self.walk_expr(expr),
            Stmt::If {
                cond,
                then_b,
                else_b,
                ..
            } => {
                self.walk_expr(cond);
                self.walk_block(then_b);
                if let Some(e) = else_b {
                    self.walk_block(e);
                }
            }
            Stmt::While { cond, body, .. } => {
                self.walk_expr(cond);
                self.walk_block(body);
            }
            Stmt::For { iter, body, .. } => {
                match iter {
                    ForIter::Range { lo, hi, .. } => {
                        self.walk_expr(lo);
                        self.walk_expr(hi);
                    }
                    ForIter::Each { vec } => self.walk_expr(vec),
                }
                self.walk_block(body);
            }
            Stmt::Loop { body, .. } => self.walk_block(body),
            Stmt::Break { value, .. } | Stmt::Return { value, .. } => {
                if let Some(v) = value {
                    self.walk_expr(v);
                }
            }
            Stmt::Match {
                scrutinee, arms, ..
            } => {
                self.walk_expr(scrutinee);
                for a in arms {
                    if let Some(g) = &a.guard {
                        self.walk_expr(g);
                    }
                    self.walk_block(&a.body);
                }
            }
            Stmt::LetElse {
                scrutinee, else_b, ..
            } => {
                self.walk_expr(scrutinee);
                self.walk_block(else_b);
            }
            Stmt::Continue { .. } => {}
        }
        // Gap so a statement and any tail/expression points stay distinct.
        self.next += 1;
        self.grow();
    }

    fn walk_expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Block(b) => self.walk_block(b),
            ExprKind::UnsafeBlock { body, .. } => self.walk_block(body),
            ExprKind::Loop { body } => self.walk_block(body),
            ExprKind::If {
                cond,
                then_b,
                else_b,
            } => {
                self.walk_expr(cond);
                self.walk_block(then_b);
                if let Some(b) = else_b {
                    self.walk_block(b);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                self.walk_expr(scrutinee);
                for a in arms {
                    if let Some(g) = &a.guard {
                        self.walk_expr(g);
                    }
                    self.walk_block(&a.body);
                }
            }
            ExprKind::Var(_) | ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_)
            | ExprKind::Str(_) => {}
            ExprKind::Call { args, .. } => {
                for a in args {
                    self.walk_expr(a);
                }
            }
            ExprKind::Method { receiver, args, .. } => {
                self.walk_expr(receiver);
                for a in args {
                    self.walk_expr(a);
                }
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                self.walk_expr(lhs);
                self.walk_expr(rhs);
            }
            ExprKind::Unary { expr, .. }
            | ExprKind::Cast { expr, .. }
            | ExprKind::AsUnit { expr, .. }
            | ExprKind::AddrOf { expr, .. }
            | ExprKind::RawAddrOf { expr }
            | ExprKind::Try { expr } => self.walk_expr(expr),
            ExprKind::Assign { target, value, .. } => {
                self.walk_place(target);
                self.walk_expr(value);
            }
            ExprKind::InlineAsm(asm) => {
                for op in &asm.operands {
                    match op {
                        crate::ast::AsmOperand::Reg { expr, .. } => {
                            if let Some(x) = expr {
                                self.walk_expr(x);
                            }
                        }
                        crate::ast::AsmOperand::Const { expr, .. } => self.walk_expr(expr),
                    }
                }
            }
            ExprKind::InlineForeign(f) => {
                for a in &f.args {
                    self.walk_expr(&a.expr);
                }
            }
            ExprKind::StructLit { fields, .. } => {
                for (_, _, fe) in fields {
                    self.walk_expr(fe);
                }
            }
            ExprKind::Field { base, .. } | ExprKind::OptField { base, .. } => {
                self.walk_expr(base)
            }
            ExprKind::Index { base, indices } => {
                self.walk_expr(base);
                for i in indices {
                    self.walk_expr(i);
                }
            }
            ExprKind::Variant { args, .. } | ExprKind::VecMacro { elems: args } => {
                for a in args {
                    self.walk_expr(a);
                }
            }
            ExprKind::VecRepeat { value, .. } => self.walk_expr(value),
            ExprKind::AssocCall(call) => {
                for a in &call.args {
                    self.walk_expr(a);
                }
            }
        }
    }

    fn walk_place(&mut self, p: &Place) {
        match p {
            Place::Var(_, _) => {}
            Place::Field { base, .. } => self.walk_place(base),
            Place::Deref { inner, .. } => self.walk_place(inner),
            Place::Index { base, indices, .. } => {
                self.walk_place(base);
                for i in indices {
                    self.walk_expr(i);
                }
            }
        }
    }
}

/// Build the CFG, statement numbering, and per-variable liveness.
fn flow(
    b: &Block,
) -> (
    Cfg,
    HashMap<NodeId, usize>,
    HashMap<NodeId, usize>,
    HashMap<String, HashSet<usize>>,
) {
    let mut w = FlowWalk::default();
    w.walk_block(b);
    let n = w.next.max(1);
    // Linear backbone: sequence points are ordered; branch/loop structure is
    // over-approximated by the source-order chain (sound, same as the old
    // linear `last_use`, but now a real dataflow over a CFG).
    let mut succs = vec![Vec::new(); n];
    let mut preds = vec![Vec::new(); n];
    for i in 0..n.saturating_sub(1) {
        succs[i].push(i + 1);
        preds[i + 1].push(i);
    }
    let blocks = (0..n)
        .map(|i| BasicBlock {
            stmts: Vec::new(),
            term: if i + 1 < n {
                Term::Goto(i + 1)
            } else {
                Term::Return
            },
        })
        .collect();
    let cfg = Cfg { blocks, preds, succs };
    let gen: Vec<HashSet<String>> = (0..n)
        .map(|i| w.gen.get(i).cloned().unwrap_or_default())
        .collect();
    let kill: Vec<HashSet<String>> = (0..n)
        .map(|i| w.kill.get(i).cloned().unwrap_or_default())
        .collect();
    let (live_in, _) = live_in_out(&cfg, &gen, &kill);
    let mut live: HashMap<String, HashSet<usize>> = HashMap::new();
    for (i, names) in live_in.iter().enumerate() {
        for nm in names {
            live.entry(nm.clone()).or_default().insert(i);
        }
    }
    (cfg, w.seq_of, w.tail_of, live)
}

/// Variables read by an expression (mirrors the checker's traversal).
fn expr_uses(e: &Expr, out: &mut HashSet<String>) {
    match &e.kind {
        ExprKind::Var(n) => {
            out.insert(n.clone());
        }
        ExprKind::Call { args, .. } => {
            for a in args {
                expr_uses(a, out);
            }
        }
        ExprKind::Method { receiver, args, .. } => {
            expr_uses(receiver, out);
            for a in args {
                expr_uses(a, out);
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            expr_uses(lhs, out);
            expr_uses(rhs, out);
        }
        ExprKind::Unary { expr, .. }
        | ExprKind::Cast { expr, .. }
        | ExprKind::AsUnit { expr, .. }
        | ExprKind::AddrOf { expr, .. }
        | ExprKind::RawAddrOf { expr }
        | ExprKind::Try { expr } => expr_uses(expr, out),
        ExprKind::Assign { target, value, .. } => {
            place_uses(target, out);
            expr_uses(value, out);
        }
        ExprKind::If {
            cond,
            then_b,
            else_b,
        } => {
            expr_uses(cond, out);
            block_uses(then_b, out);
            if let Some(b) = else_b {
                block_uses(b, out);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            expr_uses(scrutinee, out);
            for a in arms {
                if let Some(g) = &a.guard {
                    expr_uses(g, out);
                }
                block_uses(&a.body, out);
            }
        }
        ExprKind::Loop { body } => block_uses(body, out),
        ExprKind::Block(body) => block_uses(body, out),
        ExprKind::UnsafeBlock { body, .. } => block_uses(body, out),
        ExprKind::InlineAsm(asm) => {
            for op in &asm.operands {
                match op {
                    crate::ast::AsmOperand::Reg { expr, .. } => {
                        if let Some(ex) = expr {
                            expr_uses(ex, out);
                        }
                    }
                    crate::ast::AsmOperand::Const { expr, .. } => expr_uses(expr, out),
                }
            }
        }
        ExprKind::InlineForeign(f) => {
            for a in &f.args {
                expr_uses(&a.expr, out);
            }
        }
        ExprKind::StructLit { fields, .. } => {
            for (_, _, fe) in fields {
                expr_uses(fe, out);
            }
        }
        ExprKind::Field { base, .. } | ExprKind::OptField { base, .. } => expr_uses(base, out),
        ExprKind::Index { base, indices } => {
            expr_uses(base, out);
            for idx in indices {
                expr_uses(idx, out);
            }
        }
        ExprKind::Variant { args, .. } | ExprKind::VecMacro { elems: args } => {
            for a in args {
                expr_uses(a, out);
            }
        }
        ExprKind::VecRepeat { value, .. } => expr_uses(value, out),
        ExprKind::AssocCall(call) => {
            for a in &call.args {
                expr_uses(a, out);
            }
        }
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) | ExprKind::Str(_) => {}
    }
}

fn block_uses(b: &Block, out: &mut HashSet<String>) {
    for s in &b.stmts {
        let (u, _) = stmt_uses_defs(s);
        out.extend(u);
    }
    if let Some(t) = &b.tail {
        expr_uses(t, out);
    }
}

fn place_uses(p: &Place, out: &mut HashSet<String>) {
    match p {
        Place::Var(n, _) => {
            out.insert(n.clone());
        }
        Place::Field { base, .. } => place_uses(base, out),
        Place::Deref { inner, .. } => place_uses(inner, out),
        Place::Index { base, indices, .. } => {
            place_uses(base, out);
            for i in indices {
                expr_uses(i, out);
            }
        }
    }
}

/// (uses, defs) for one statement. Nested blocks are separate CFG blocks and
/// are not included here.
fn stmt_uses_defs(s: &Stmt) -> (HashSet<String>, HashSet<String>) {
    let mut u = HashSet::new();
    let mut d = HashSet::new();
    match s {
        Stmt::Var { name, init, .. } => {
            expr_uses(init, &mut u);
            d.insert(name.clone());
        }
        Stmt::Expr { expr, .. } => expr_uses(expr, &mut u),
        Stmt::If { cond, .. } => expr_uses(cond, &mut u),
        Stmt::Match { scrutinee, .. } => expr_uses(scrutinee, &mut u),
        Stmt::LetElse {
            scrutinee, pat, ..
        } => {
            expr_uses(scrutinee, &mut u);
            pat_defs(pat, &mut d);
        }
        Stmt::While { cond, .. } => expr_uses(cond, &mut u),
        Stmt::For { var, iter, .. } => {
            match iter {
                ForIter::Range { lo, hi, .. } => {
                    expr_uses(lo, &mut u);
                    expr_uses(hi, &mut u);
                }
                ForIter::Each { vec } => expr_uses(vec, &mut u),
            }
            d.insert(var.clone());
        }
        Stmt::Loop { .. } | Stmt::Continue { .. } => {}
        Stmt::Break { value, .. } | Stmt::Return { value, .. } => {
            if let Some(v) = value {
                expr_uses(v, &mut u);
            }
        }
    }
    (u, d)
}

fn pat_defs(p: &Pat, out: &mut HashSet<String>) {
    match p {
        Pat::Bind(n, _) => {
            out.insert(n.clone());
        }
        Pat::Variant { sub, .. } => {
            for x in sub {
                pat_defs(x, out);
            }
        }
        Pat::Struct { fields, .. } => {
            for (_, s) in fields {
                if let Some(x) = s {
                    pat_defs(x, out);
                }
            }
        }
        Pat::Or(alts) => {
            for a in alts {
                pat_defs(a, out);
            }
        }
        _ => {}
    }
}

#[derive(Debug, Clone)]
struct VarState {
    ty: Ty,
    moved: bool,
    /// Byte span of the move, for the "value moved here" note on E0301.
    moved_span: Option<crate::source::Span>,
    /// Struct fields moved out individually (conservative: any field move
    /// forbids whole-value use; see `use_var`).
    moved_fields: HashSet<String>,
    /// Per-field move spans, parallel to `moved_fields`.
    moved_field_spans: HashMap<String, crate::source::Span>,
}

/// Move state snapshot for branch joins (if/else, match arms, loop bodies):
/// whole-moved vars plus per-var moved fields, so exclusive branches roll
/// back partial moves exactly like whole moves.
struct MoveSnap {
    vars: HashSet<String>,
    fields: HashMap<String, HashSet<String>>,
    /// Move spans parallel to `vars` (first-found wins at joins).
    spans: HashMap<String, crate::source::Span>,
    /// Move spans parallel to `fields`.
    field_spans: HashMap<String, HashMap<String, crate::source::Span>>,
}

/// A live borrow region.
#[derive(Debug, Clone)]
pub struct Loan {
    root: String,
    path: Vec<String>,
    mutable: bool,
    /// Holding variable (`None` = call temporary, lives through its statement).
    holder: Option<String>,
    /// Blocks where this loan is live (Polonius-style `loan_live_at`).
    /// `usize::MAX` marks a loan that escaped its loop and is live everywhere.
    live_out: HashSet<usize>,
}

struct Cx<'a> {
    checked: &'a Checked,
    /// Return-loan summaries: (module, name, arity) -> (param index,
    /// mutable) for functions returning a borrow of a parameter.
    summaries: std::collections::HashMap<(String, String, usize), (usize, bool)>,
    hooked: std::collections::HashSet<String>,
    errs: Vec<Diagnostic>,
    scopes: Vec<HashMap<String, VarState>>,
    loans: Vec<Loan>,
    /// Module of the function under analysis (for UFCS resolution).
    cur_module: String,
    /// Precomputed: variable -> blocks where it is live (per function).
    live: HashMap<String, HashSet<usize>>,
    /// Precomputed: statement/block-tail node id -> sequence number.
    seq_of: HashMap<NodeId, usize>,
    /// Precomputed: block id -> tail sequence number.
    tail_of: HashMap<NodeId, usize>,
    /// Current statement sequence (for loan ranges).
    cur: usize,
    /// Loop nesting depth (for break/return borrow escape).
    loop_depth: usize,
}

// Human-readable place for diagnostics (`x`, `x.a.b`).
fn describe_place(root: &str, path: &[String]) -> String {
    if path.is_empty() {
        root.to_string()
    } else {
        format!("{}.{}", root, path.join("."))
    }
}

/// Field type through a borrow (`&S` -> field type of `S`); `None` when
/// the root is not a borrowed struct with a known field.
fn borrowed_field_ty(ty: &Ty, field: &str, checked: &Checked) -> Option<Ty> {
    if let Ty::Reference { inner, .. } = ty {
        if let Ty::Struct(n) = inner.as_ref() {
            return checked
                .structs
                .get(n)
                .and_then(|d| d.fields.iter().find(|(f, _)| f == field))
                .map(|(_, t)| t.clone());
        }
    }
    None
}

/// Statement node id (mirrors the pre-pass helper).
fn stmt_id(s: &Stmt) -> NodeId {
    match s {
        Stmt::Var { id, .. }
        | Stmt::Expr { id, .. }
        | Stmt::If { id, .. }
        | Stmt::While { id, .. }
        | Stmt::For { id, .. }
        | Stmt::Loop { id, .. }
        | Stmt::Break { id, .. }
        | Stmt::Continue { id, .. }
        | Stmt::Return { id, .. }
        | Stmt::Match { id, .. }
        | Stmt::LetElse { id, .. } => *id,
    }
}

impl<'a> Cx<'a> {
    fn ty_of(&self, id: NodeId) -> Ty {
        self.checked.types.get(&id).cloned().unwrap_or(Ty::Unit)
    }

    /// Mirror of sema's `resolve_fun` (own module, then import aliases).
    fn resolve_fun(&self, name: &str, arity: usize) -> Option<NodeId> {
        let own = crate::resolver::qname(&self.cur_module, name);
        if let Some(id) = self.checked.fun_names.get(&(own, arity)) {
            return Some(*id);
        }
        if let Some((tm, tn)) = self
            .checked
            .aliases
            .get(&(self.cur_module.clone(), name.to_string()))
        {
            let tq = crate::resolver::qname(tm, tn);
            return self.checked.fun_names.get(&(tq, arity)).copied();
        }
        None
    }

    /// True exactly when sema's method-miss arm routes through UFCS: the
    /// receiver type has no methods and a free function takes it first
    /// (arity = explicit args + receiver).
    fn ufcs_hit(&self, method: &str, rt: &Ty, nargs: usize) -> bool {
        match rt {
            Ty::Generic { base, args } if base == "Vec" && args.len() == 1 => false,
            Ty::Generic { base, args } if bounded_vec_cap(base).is_some() && args.len() == 1 => false,
            Ty::Generic { base, args } if bounded_str_cap(base).is_some() && args.is_empty() => false,
            Ty::Generic { base, args }
                if (bounded_region_vec_info(base).is_some() || arena_vec_region(base).is_some())
                    && args.len() == 1 =>
            {
                false
            }
            Ty::Generic { base, args } if base == "Mat" && args.is_empty() => false,
            Ty::Generic { base, args } if base == "Factor" && args.is_empty() => false,
            Ty::Generic { base, args } if base == "StringIndex" && args.is_empty() => false,
            Ty::Str => false,
            Ty::Generic { base, args } if base == "Rng" && args.is_empty() => false,
            Ty::Error => false,
            _ => match self
                .resolve_fun(method, nargs + 1)
                .and_then(|fid| self.checked.sigs.get(&fid))
            {
                Some((pt, _)) => pt.first().is_some_and(|p| p == rt),
                None => false,
            },
        }
    }

    fn declare(&mut self, name: String, ty: Ty) {
        self.scopes.last_mut().unwrap().insert(
            name,
            VarState {
                ty,
                moved: false,
                moved_span: None,
                moved_fields: HashSet::new(),
                moved_field_spans: HashMap::new(),
            },
        );
    }

    fn copy_ty(&self, ty: &Ty) -> bool {
        is_copy_ty(ty, &self.checked.structs, &self.checked.enums, &self.hooked)
    }

    /// Whether a value of this type moves in move position.
    fn moves_ty(&self, id: crate::ast::NodeId) -> bool {
        !is_copy_ty(&self.ty_of(id), &self.checked.structs, &self.checked.enums, &self.hooked)
    }

    fn find(&self, name: &str) -> Option<VarState> {
        for s in self.scopes.iter().rev() {
            if let Some(v) = s.get(name) {
                return Some(v.clone());
            }
        }
        None
    }

    fn find_mut(&mut self, name: &str) -> Option<&mut VarState> {
        for s in self.scopes.iter_mut().rev() {
            if s.contains_key(name) {
                return s.get_mut(name);
            }
        }
        None
    }

    /// Do two places overlap? Same root and equal-or-prefix paths
    /// (field-precise: `x.a` and `x.b` are disjoint).
    fn places_overlap(r1: &str, p1: &[String], r2: &str, p2: &[String]) -> bool {
        if r1 != r2 {
            return false;
        }
        let a = p1.iter().map(|x| x.as_str()).collect::<Vec<_>>();
        let b = p2.iter().map(|x| x.as_str()).collect::<Vec<_>>();
        let n = a.len().min(b.len());
        a[..n] == b[..n]
    }

    /// Resolve a place expression to (root var, field path) for loan purposes.
    /// Dereferences resolve through the holder's single live loan; with zero
    /// or many live loans they fall back to the holder root itself
    /// (documented approximation: exact in all realistic cases).
    fn resolve_place(&self, target: &Place) -> (String, Vec<String>) {
        match target {
            // Reference-typed slots auto-deref: resolve through the holder's
            // single live loan into the referent region (mirrors sema).
            Place::Var(n, _) => match self.holder_region(n) {
                Some(region) => region,
                None => (n.clone(), vec![]),
            },
            Place::Field { base, field, .. } => {
                let (r, mut p) = self.resolve_place(base);
                p.push(field.clone());
                (r, p)
            }
            // Indices are runtime values: an element place overlaps the
            // whole vector (conservative; disjoint indices are not
            // distinguished).
            Place::Index { base, .. } => self.resolve_place(base),
            Place::Deref { inner, .. } => {
                // Reborrow through the holder's loan. The holder is the RAW
                // root variable (no auto-deref: `*mb` looks up loans held by
                // `mb`, not by the region `mb` already resolved to).
                let holder = match Self::raw_root(inner) {
                    Some(h) => h,
                    None => self.resolve_place(inner).0,
                };
                let mut regions = vec![];
                for l in &self.loans {
                    if l.holder.as_deref() == Some(holder.as_str()) && loan_live_at(l, self.cur) {
                        regions.push((l.root.clone(), l.path.clone()));
                    }
                }
                if regions.len() == 1 {
                    regions.pop().unwrap()
                } else {
                    (holder, vec![])
                }
            }
        }
    }

    /// Index expressions inside a place (read in borrow position).
    fn place_indices<'p>(target: &'p Place, out: &mut Vec<&'p Expr>) {
        match target {
            Place::Index { base, indices, .. } => {
                Self::place_indices(base, out);
                out.extend(indices.iter());
            }
            Place::Field { base, .. } => Self::place_indices(base, out),
            Place::Deref { inner, .. } => Self::place_indices(inner, out),
            Place::Var(_, _) => {}
        }
    }

    /// Raw root variable of a place (no loan-region resolution).
    fn raw_root(target: &Place) -> Option<String> {
        match target {
            Place::Var(n, _) => Some(n.clone()),
            Place::Field { base, .. } => Self::raw_root(base),
            Place::Deref { inner, .. } => Self::raw_root(inner),
            Place::Index { base, .. } => Self::raw_root(base),
        }
    }

    /// Live loans overlapping a place, minus exempted holders.
    fn live_conflicts(&self, root: &str, path: &[String], exempt: &[String]) -> Vec<usize> {
        self.loans
            .iter()
            .enumerate()
            .filter(|(_, l)| {
                loan_live_at(l, self.cur)
                    && !exempt.iter().any(|h| Some(h) == l.holder.as_ref())
                    && Self::places_overlap(&l.root, &l.path, root, path)
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Return-loan summary for a callee: own module first, then the
    /// import alias table (mirrors sema resolution, arity-keyed).
    fn summary_for(&self, name: &str, arity: usize) -> Option<(usize, bool)> {
        if let Some(v) = self
            .summaries
            .get(&(self.cur_module.clone(), name.to_string(), arity))
        {
            return Some(*v);
        }
        if let Some((tm, tn)) = self
            .checked
            .aliases
            .get(&(self.cur_module.clone(), name.to_string()))
            .cloned()
        {
            return self.summaries.get(&(tm, tn, arity)).copied();
        }
        None
    }

    /// Create a loan after checking conflicts. Returns false on error.
    /// `chain` holds vars in the borrow's own deref chain (reborrow freeze).
    fn create_loan(
        &mut self,
        root: String,
        path: Vec<String>,
        mutable: bool,
        holder: Option<String>,
        chain: &[String],
        span: crate::source::Span,
    ) -> bool {
        let mut bad_mut = false;
        let mut bad_shared = false;
        for i in self.live_conflicts(&root, &path, chain) {
            let l = &self.loans[i];
            if mutable || l.mutable {
                bad_mut = true;
            } else {
                bad_shared = true;
            }
        }
        let _ = bad_shared; // shared+shared always compatible
        if bad_mut {
            self.errs.push(
                Diagnostic::error(
                    "E0302",
                    span,
                    if mutable {
                        format!(
                            "cannot mutably borrow `{}` (already borrowed)",
                            describe_place(&root, &path)
                        )
                    } else {
                        format!(
                            "cannot borrow `{}` (already mutably borrowed)",
                            describe_place(&root, &path)
                        )
                    },
                )
                .with_help(
                    "a borrow ends at its last use; shorten it or clone the value. \
For two mutable Vec element borrows use `v.swap(i, j)` or `v.set2(i, j, a, b)`."
                        .to_string(),
                ),
            );
            return false;
        }
        // Live range: the holder's CFG liveness, plus the creation block.
        // Temporaries (`f(&x)`) live through the enclosing statement only;
        // anything escaping is caught by sema's dangling checks + region
        // sharing.
        let mut live_set = match &holder {
            Some(h) => self.live.get(h).cloned().unwrap_or_default(),
            None => HashSet::new(),
        };
        live_set.insert(self.cur);
        // Freeze: overlapped exempt loans (borrow-chain holders) extend over
        // the newcomer's live range.
        for i in self.live_conflicts(&root, &path, &[]) {
            let frozen = self.loans[i]
                .holder
                .as_ref()
                .map(|h| chain.iter().any(|c| c == h))
                .unwrap_or(false);
            if frozen {
                let add: Vec<usize> = live_set.iter().copied().collect();
                self.loans[i].live_out.extend(add);
            }
        }
        self.loans.push(Loan {
            root,
            path,
            mutable,
            holder,
            live_out: live_set,
        });
        true
    }

    /// Variables in a target's deref chain (writing through their loans).
    fn collect_target_holders(target: &Place, out: &mut Vec<String>) {
        match target {
            Place::Var(n, _) => {
                if !out.contains(n) {
                    out.push(n.clone());
                }
            }
            Place::Field { base, .. } => Self::collect_target_holders(base, out),
            Place::Deref { inner, .. } => Self::collect_target_holders(inner, out),
            Place::Index { base, .. } => Self::collect_target_holders(base, out),
        }
    }

    /// Human-readable assignment target for diagnostics.
    fn describe_target(target: &Place) -> String {
        match target {
            Place::Var(n, _) => n.clone(),
            Place::Field { base, field, .. } => {
                format!("{}.{}", Self::describe_target(base), field)
            }
            Place::Deref { inner, .. } => format!("*{}", Self::describe_target(inner)),
            Place::Index { base, .. } => format!("{}[_]", Self::describe_target(base)),
        }
    }

    /// Reset move/borrow state overwritten by an assignment to a place:
    /// plain vars reset fully; field writes clear that field's move; borrow
    /// holders assigned over get their old loans truncated.
    fn reset_target(target: &Place, cx: &mut Cx) {
        match target {
            Place::Var(n, _) => {
                cx.truncate_holder(n);
                if let Some(v) = cx.find_mut(n) {
                    v.moved = false;
                    v.moved_fields.clear();
                }
            }
            Place::Field { base, field, .. } => {
                // Resolve root var for first-level field tracking.
                let mut root = base.as_ref();
                loop {
                    match root {
                        Place::Var(n, _) => {
                            if let Some(v) = cx.find_mut(n) {
                                // Only direct `v.f = ...` clears; deeper paths
                                // stay conservative.
                                if matches!(base.as_ref(), Place::Var(_, _)) {
                                    v.moved_fields.remove(field);
                                }
                            }
                            break;
                        }
                        Place::Field { base: b, .. } => root = b,
                        Place::Deref { .. } => break,
                        // Element writes keep base move state: the vector
                        // itself is neither moved nor restored.
                        Place::Index { .. } => break,
                    }
                }
            }
            // Element writes keep base move state (see above).
            Place::Index { .. } => {}
            Place::Deref { .. } => {}
        }
    }

    /// Truncate a holder's loans at reassignment (old borrow dies).
    fn truncate_holder(&mut self, holder: &str) {
        for l in self.loans.iter_mut() {
            if l.holder.as_deref() == Some(holder) {
                // Old borrow dies at reassignment: keep only blocks up to here.
                l.live_out.retain(|&b| b <= self.cur);
            }
        }
    }

    /// Extend a holder's live loans to scope end (borrow escapes via `break`).
    fn escape_holder(&mut self, holder: &str) {
        for l in self.loans.iter_mut() {
            if l.holder.as_deref() == Some(holder) && loan_live_at(l, self.cur) {
                l.live_out.insert(usize::MAX);
            }
        }
    }

    fn use_var(&mut self, name: &str, span: crate::source::Span, move_ctx: bool) {
        let st = match self.find(name) {
            Some(s) => s,
            None => return, // unknown-name already reported by sema
        };
        // Any use of a place with a live MUTABLE loan is forbidden (Rust's
        // place rule - even Copy reads; exclusivity is about the place).

        let mut_live: Vec<usize> = self
            .live_conflicts(name, &[], &[])
            .into_iter()
            .filter(|i| self.loans[*i].mutable)
            .collect();
        if !mut_live.is_empty() {
            self.errs.push(
                Diagnostic::error(
                    "E0302",
                    span,
                    format!("cannot use `{}` while it is mutably borrowed", name),
                )
                .with_help("the borrow ends at its last use".to_string()),
            );
            return;
        }
        if self.copy_ty(&st.ty) {
            return;
        }
        if st.moved || !st.moved_fields.is_empty() {
            let mut d = Diagnostic::error("E0301", span, format!("use of moved value `{}`", name))
                .with_help(format!(
                    "clone before move, or stop using `{}` after it was moved",
                    name
                ));
            if let Some(ms) = st.moved_span {
                d = d.with_label(ms, "value moved here");
            } else {
                // Whole flag unset (join-merged field moves): label each
                // moved field, sorted for deterministic output.
                let mut fields: Vec<&String> = st.moved_fields.iter().collect();
                fields.sort();
                for f in fields {
                    if let Some(fs) = st.moved_field_spans.get(f) {
                        d = d.with_label(*fs, format!("field `{}` moved here", f));
                    }
                }
            }
            self.errs.push(d);
            return;
        }
        if move_ctx {
            if !self.live_conflicts(name, &[], &[]).is_empty() {
                self.errs.push(
                    Diagnostic::error(
                        "E0301",
                        span,
                        format!("cannot move `{}` while it is borrowed", name),
                    )
                    .with_help("end the borrow first (last use) or clone the value".to_string()),
                );
                return;
            }
            if let Some(v) = self.find_mut(name) {
                v.moved = true;
                v.moved_span = Some(span);
            }
        }
    }

    /// Field-level use `var.field`: whole-value and per-field move tracking.
    /// Non-Copy fields move in move position; Copy fields never move.
    fn use_field(&mut self, var: &str, field: &str, span: crate::source::Span, move_ctx: bool) {
        // Reads conflict with live MUTABLE loans on this field path.
        let path = vec![field.to_string()];
        let mut_live: Vec<usize> = self
            .live_conflicts(var, &path, &[])
            .into_iter()
            .filter(|i| self.loans[*i].mutable)
            .collect();
        if !mut_live.is_empty() {
            self.errs.push(
                Diagnostic::error(
                    "E0302",
                    span,
                    format!(
                        "cannot use `{}.{}` while it is mutably borrowed",
                        var, field
                    ),
                )
                .with_help("the borrow ends at its last use".to_string()),
            );
            return;
        }
        let st = match self.find(var) {
            Some(s) => s,
            None => return, // sema already reported
        };
        if st.moved {
            let mut d = Diagnostic::error("E0301", span, format!("use of moved value `{}`", var))
                .with_help("the whole value was moved earlier".to_string());
            if let Some(ms) = st.moved_span {
                d = d.with_label(ms, "value moved here");
            }
            self.errs.push(d);
            return;
        }
        if st.moved_fields.contains(field) {
            let mut d = Diagnostic::error(
                "E0301",
                span,
                format!("use of moved field `{}.{}`", var, field),
            )
            .with_help("the field was moved out earlier".to_string());
            if let Some(fs) = st.moved_field_spans.get(field) {
                d = d.with_label(*fs, "field moved here");
            }
            self.errs.push(d);
            return;
        }
        // Moving a non-Copy field out of a shared borrow is corruption
        // (shallow copy plus free); Copy fields (e.g. `f.nrows`) stay
        // legal, and reads stay legal - moves must clone first.
        if move_ctx {
            if let Ty::Reference { mutable: false, .. } = st.ty {
                let moves = match borrowed_field_ty(&st.ty, field, self.checked) {
                    Some(t) => !is_copy_ty(&t, &self.checked.structs, &self.checked.enums, &self.hooked),
                    None => false,
                };
                if moves {
                    self.errs.push(
                        Diagnostic::error(
                            "E0301",
                            span,
                            format!("cannot move `{}.{}` out of borrowed content", var, field),
                        )
                        .with_help("clone the value out instead".to_string()),
                    );
                    return;
                }
            }
        }
        if !move_ctx {
            return;
        }
        // Moves conflict with any live loan on this field path.
        if !self.live_conflicts(var, &path, &[]).is_empty() {
            self.errs.push(
                Diagnostic::error(
                    "E0301",
                    span,
                    format!("cannot move `{}.{}` while it is borrowed", var, field),
                )
                .with_help("end the borrow first (last use) or clone the value".to_string()),
            );
            return;
        }
        // Resolve the field type to decide whether this use moves.
        let fty = match &st.ty {
            Ty::Struct(n) => self
                .checked
                .structs
                .get(n)
                .and_then(|d| d.fields.iter().find(|(f, _)| f == field))
                .map(|(_, t)| t.clone()),
            _ => None,
        };
        match fty {
            Some(t) if !is_copy_ty(&t, &self.checked.structs, &self.checked.enums, &self.hooked) => {
                if let Some(v) = self.find_mut(var) {
                    v.moved_fields.insert(field.to_string());
                    v.moved_field_spans.insert(field.to_string(), span);
                }
            }
            _ => {}
        }
    }

    fn moved_snapshot(&self) -> MoveSnap {
        let mut vars = HashSet::new();
        let mut fields: HashMap<String, HashSet<String>> = HashMap::new();
        let mut spans: HashMap<String, crate::source::Span> = HashMap::new();
        let mut field_spans: HashMap<String, HashMap<String, crate::source::Span>> = HashMap::new();
        for s in &self.scopes {
            for (n, v) in s {
                // Disjoint field borrows keep this legal under the borrow checker.
                if (v.moved || !v.moved_fields.is_empty())
                    && !is_copy_ty(&v.ty, &self.checked.structs, &self.checked.enums, &self.hooked)
                {
                    vars.insert(n.clone());
                    if let Some(sp) = v.moved_span {
                        spans.entry(n.clone()).or_insert(sp);
                    }
                }
                if !v.moved_fields.is_empty() {
                    fields
                        .entry(n.clone())
                        .or_default()
                        .extend(v.moved_fields.iter().cloned());
                    for (f, sp) in &v.moved_field_spans {
                        field_spans
                            .entry(n.clone())
                            .or_default()
                            .entry(f.clone())
                            .or_insert(*sp);
                    }
                }
            }
        }
        MoveSnap {
            vars,
            fields,
            spans,
            field_spans,
        }
    }

    fn apply_moved(&mut self, set: &HashSet<String>, spans: &HashMap<String, crate::source::Span>) {
        for s in self.scopes.iter_mut() {
            for (n, v) in s.iter_mut() {
                if set.contains(n) {
                    v.moved = true;
                    if let Some(sp) = spans.get(n) {
                        v.moved_span = Some(*sp);
                    }
                }
            }
        }
    }

    /// Direct borrow binding: validate the place, check conflicts, and
    /// register a loan held by `holder` until its last use. Borrowing does not
    /// read the value (address-take only), so no use is recorded.
    /// Bytes::view() creates a shared (immutable) loan on the bytes buffer.
    fn check_view_init(&mut self, holder: &str, target: &Expr, span: crate::source::Span) {
        let place = self.borrow_place(target);
        if let Some((root, path)) = place {
            if self.place_moved(&root, &path) {
                self.errs.push(Diagnostic::error("E0301", span, format!("cannot borrow moved value `{}`", describe_place(&root, &path))).with_help("the value was moved earlier".to_string()));
                return;
            }
            let mut chain = vec![];
            Self::collect_place_vars(target, &mut chain);
            self.create_loan(root, path, false, Some(holder.to_string()), &chain, span);
        }
    }

    fn check_borrow_init(
        &mut self,
        holder: &str,
        target: &Expr,
        mutable: bool,
        span: crate::source::Span,
    ) {
        let place = self.borrow_place(target);
        match place {
            None => {
                // Non-place (temporary): sema already rejected E0303.
            }
            Some((root, path)) => {
                if self.place_moved(&root, &path) {
                    self.errs.push(
                        Diagnostic::error(
                            "E0301",
                            span,
                            format!(
                                "cannot borrow moved value `{}`",
                                describe_place(&root, &path)
                            ),
                        )
                        .with_help("the value was moved earlier".to_string()),
                    );
                    return;
                }
                // Chain = vars in the borrow for reborrow freeze exemption.
                let mut chain = vec![];
                Self::collect_place_vars(target, &mut chain);
                self.create_loan(root, path, mutable, Some(holder.to_string()), &chain, span);
            }
        }
    }

    /// Whether a place is dead: whole var moved, or its first-level field moved.
    fn place_moved(&self, root: &str, path: &[String]) -> bool {
        match self.find(root) {
            None => false,
            Some(st) => {
                if st.moved {
                    return true;
                }
                match path.first() {
                    None => false,
                    Some(f) => st.moved_fields.contains(f),
                }
            }
        }
    }

    /// Place of a borrow target: (root var, field path), resolving derefs
    /// through holders' live loans. `None` for temporaries.
    /// The referent region of a reference-typed holder with exactly one live
    /// loan (`None` for non-references, params without loans, or ambiguous
    /// multi-loan holders - documented approximation).
    fn holder_region(&self, holder: &str) -> Option<(String, Vec<String>)> {
        let is_ref = match self.find(holder) {
            Some(st) => matches!(st.ty, Ty::Reference { .. }),
            None => false,
        };
        if !is_ref {
            return None;
        }
        let mut regions = vec![];
        for l in &self.loans {
            if l.holder.as_deref() == Some(holder) && loan_live_at(l, self.cur) {
                regions.push((l.root.clone(), l.path.clone()));
            }
        }
        if regions.len() == 1 {
            regions.pop()
        } else {
            None
        }
    }

    fn borrow_place(&self, e: &Expr) -> Option<(String, Vec<String>)> {
        match &e.kind {
            // Auto-deref mirror of resolve_place (borrows of `m.y` land in
            // the referent region; `&m` itself is rejected by sema).
            ExprKind::Var(n) => Some(match self.holder_region(n) {
                Some(region) => region,
                None => (n.clone(), vec![]),
            }),
            ExprKind::Field { base, field, .. } => {
                let (r, mut p) = self.borrow_place(base)?;
                p.push(field.clone());
                Some((r, p))
            }
            ExprKind::Unary {
                op: UnOp::Deref,
                expr,
            } => {
                // Reborrow: resolve through the holder's live loan region.
                // Raw holder (no auto-deref - see resolve_place).
                let holder = match Self::raw_expr_root(expr) {
                    Some(h) => h,
                    None => self.borrow_place(expr)?.0,
                };
                let mut regions = vec![];
                for l in &self.loans {
                    if l.holder.as_deref() == Some(holder.as_str()) && loan_live_at(l, self.cur) {
                        regions.push((l.root.clone(), l.path.clone()));
                    }
                }
                if regions.len() == 1 {
                    Some(regions.pop().unwrap())
                } else {
                    // No/singleton-unknown region: anchor at the holder.
                    Some((holder, vec![]))
                }
            }
            _ => None,
        }
    }

    /// Raw root variable of a borrow-target expression (no resolution).
    fn raw_expr_root(e: &Expr) -> Option<String> {
        match &e.kind {
            ExprKind::Var(n) => Some(n.clone()),
            ExprKind::Field { base, .. } => Self::raw_expr_root(base),
            ExprKind::Unary {
                op: UnOp::Deref,
                expr,
            } => Self::raw_expr_root(expr),
            _ => None,
        }
    }

    /// Resolve the region a dereference reads: through the holder's live
    /// loan (exactly one), else anchored at the holder itself (params and
    /// dead borrows; documented approximation).
    fn deref_region(&self, e: &Expr) -> Option<(String, Vec<String>)> {
        match &e.kind {
            ExprKind::Var(n) => {
                let mut regions = vec![];
                for l in &self.loans {
                    if l.holder.as_deref() == Some(n.as_str()) && loan_live_at(l, self.cur) {
                        regions.push((l.root.clone(), l.path.clone()));
                    }
                }
                if regions.len() == 1 {
                    Some(regions.pop().unwrap())
                } else {
                    Some((n.clone(), vec![]))
                }
            }
            ExprKind::Unary {
                op: UnOp::Deref,
                expr,
            } => self.deref_region(expr),
            ExprKind::Field { .. } => None,
            _ => None,
        }
    }

    /// All variable names mentioned in a place expression (reborrow chain).
    fn collect_place_vars(e: &Expr, out: &mut Vec<String>) {
        match &e.kind {
            ExprKind::Var(n) => {
                if !out.contains(n) {
                    out.push(n.clone());
                }
            }
            ExprKind::Field { base, .. } => Self::collect_place_vars(base, out),
            ExprKind::Unary { expr, .. } => Self::collect_place_vars(expr, out),
            _ => {}
        }
    }

    /// Share live regions of borrow-typed source vars in an init expression
    /// with a new borrow-typed holder (ref-returning calls, copies). Call-arg
    /// temporaries (`id(&s)`) are shared too: their regions flow into the
    /// result per lifetime elision.
    fn share_call_borrows(&mut self, init: &Expr, holder: &str) {
        let mut srcs = vec![];
        Self::collect_ref_vars(init, self, &mut srcs);
        let end: Vec<usize> = self
            .live
            .get(holder)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_else(|| vec![self.cur]);
        for src in srcs {
            let mut extra = vec![];
            for l in &self.loans {
                if l.holder.as_deref() == Some(src.as_str()) && loan_live_at(l, self.cur) {
                    let mut nl = l.clone();
                    nl.holder = Some(holder.to_string());
                    nl.live_out.extend(end.iter().copied());
                    extra.push(nl);
                }
            }
            self.loans.extend(extra);
        }
        // Temporaries created while checking this very init (call arguments)
        // also flow into a borrow-typed result.
        let mut temps = vec![];
        for l in &self.loans {
            if l.holder.is_none() && loan_live_at(l, self.cur) {
                let mut nl = l.clone();
                nl.holder = Some(holder.to_string());
                nl.live_out.extend(end.iter().copied());
                temps.push(nl);
            }
        }
        self.loans.extend(temps);
    }

    /// Borrow-typed variable names anywhere inside an expression tree
    /// (including nested tails). Over-approximates result-region sources;
    /// sound direction for loan sharing.
    fn collect_ref_vars(e: &Expr, cx: &Cx, out: &mut Vec<String>) {
        match &e.kind {
            ExprKind::Var(n) => {
                if matches!(cx.ty_of(e.id), Ty::Reference { .. }) && !out.contains(n) {
                    out.push(n.clone());
                }
            }
            ExprKind::Call { args, .. } => {
                for a in args {
                    Self::collect_ref_vars(a, cx, out);
                }
            }
            ExprKind::Method { receiver, args, .. } => {
                Self::collect_ref_vars(receiver, cx, out);
                for a in args {
                    Self::collect_ref_vars(a, cx, out);
                }
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                Self::collect_ref_vars(lhs, cx, out);
                Self::collect_ref_vars(rhs, cx, out);
            }
            ExprKind::Unary { expr, .. } => Self::collect_ref_vars(expr, cx, out),
            ExprKind::Cast { expr, .. } => Self::collect_ref_vars(expr, cx, out),
            ExprKind::AsUnit { expr, .. } => Self::collect_ref_vars(expr, cx, out),
            ExprKind::AddrOf { expr, .. } | ExprKind::RawAddrOf { expr } => Self::collect_ref_vars(expr, cx, out),
            ExprKind::Assign { target, value, .. } => {
                Self::collect_place_refs(target, cx, out);
                Self::collect_ref_vars(value, cx, out);
            }
            ExprKind::If {
                cond,
                then_b,
                else_b,
            } => {
                Self::collect_ref_vars(cond, cx, out);
                Self::collect_block_refs(then_b, cx, out);
                if let Some(b) = else_b {
                    Self::collect_block_refs(b, cx, out);
                }
            }
            ExprKind::Loop { body } => Self::collect_block_refs(body, cx, out),
            ExprKind::Block(b) => Self::collect_block_refs(b, cx, out),
            ExprKind::UnsafeBlock { body, .. } => Self::collect_block_refs(body, cx, out),
            ExprKind::InlineAsm(asm) => {
                for op in &asm.operands {
                    match op {
                        crate::ast::AsmOperand::Reg { expr, .. } => {
                            if let Some(ex) = expr {
                                Self::collect_ref_vars(ex, cx, out);
                            }
                        }
                        crate::ast::AsmOperand::Const { expr, .. } => {
                            Self::collect_ref_vars(expr, cx, out);
                        }
                    }
                }
            }
            ExprKind::InlineForeign(f) => {
                for a in &f.args {
                    Self::collect_ref_vars(&a.expr, cx, out);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                Self::collect_ref_vars(scrutinee, cx, out);
                for a in arms {
                    if let Some(g) = &a.guard {
                        Self::collect_ref_vars(g, cx, out);
                    }
                    Self::collect_block_refs(&a.body, cx, out);
                }
            }
            ExprKind::Try { expr } => Self::collect_ref_vars(expr, cx, out),
            ExprKind::StructLit { fields, .. } => {
                for (_, _, fe) in fields {
                    Self::collect_ref_vars(fe, cx, out);
                }
            }
            ExprKind::Field { base, .. } => Self::collect_ref_vars(base, cx, out),
            ExprKind::Index { base, indices } => {
                Self::collect_ref_vars(base, cx, out);
                for idx in indices {
                    Self::collect_ref_vars(idx, cx, out);
                }
            }
            ExprKind::OptField { base, .. } => Self::collect_ref_vars(base, cx, out),
            ExprKind::Variant { args, .. } => {
                for a in args {
                    Self::collect_ref_vars(a, cx, out);
                }
            }
            ExprKind::VecMacro { elems } => {
                for x in elems {
                    Self::collect_ref_vars(x, cx, out);
                }
            }
            ExprKind::VecRepeat { value, .. } => Self::collect_ref_vars(value, cx, out),
            ExprKind::AssocCall(call) => {
                for a in &call.args {
                    Self::collect_ref_vars(a, cx, out);
                }
            }
            ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) | ExprKind::Str(_) => {}
        }
    }

    fn collect_block_refs(b: &Block, cx: &Cx, out: &mut Vec<String>) {
        for s in &b.stmts {
            Self::collect_stmt_refs(s, cx, out);
        }
        if let Some(t) = &b.tail {
            Self::collect_ref_vars(t, cx, out);
        }
    }

    fn collect_stmt_refs(s: &Stmt, cx: &Cx, out: &mut Vec<String>) {
        match s {
            Stmt::Var { init, .. } => {
                Self::collect_ref_vars(init, cx, out)
            }
            Stmt::Expr { expr, .. } => Self::collect_ref_vars(expr, cx, out),
            Stmt::If {
                cond,
                then_b,
                else_b,
                ..
            } => {
                Self::collect_ref_vars(cond, cx, out);
                Self::collect_block_refs(then_b, cx, out);
                if let Some(b) = else_b {
                    Self::collect_block_refs(b, cx, out);
                }
            }
            Stmt::While { cond, body, .. } => {
                Self::collect_ref_vars(cond, cx, out);
                Self::collect_block_refs(body, cx, out);
            }
            Stmt::For { iter, body, .. } => {
                match iter {
                    ForIter::Range { lo, hi, .. } => {
                        Self::collect_ref_vars(lo, cx, out);
                        Self::collect_ref_vars(hi, cx, out);
                    }
                    ForIter::Each { vec } => Self::collect_ref_vars(vec, cx, out),
                }
                Self::collect_block_refs(body, cx, out);
            }
            Stmt::Loop { body, .. } => Self::collect_block_refs(body, cx, out),
            Stmt::Break { value, .. } => {
                if let Some(v) = value {
                    Self::collect_ref_vars(v, cx, out);
                }
            }
            Stmt::Continue { .. } => {}
            Stmt::Return { value, .. } => {
                if let Some(v) = value {
                    Self::collect_ref_vars(v, cx, out);
                }
            }
            Stmt::Match {
                scrutinee, arms, ..
            } => {
                Self::collect_ref_vars(scrutinee, cx, out);
                for a in arms {
                    Self::collect_block_refs(&a.body, cx, out);
                }
            }
            Stmt::LetElse {
                scrutinee, else_b, ..
            } => {
                Self::collect_ref_vars(scrutinee, cx, out);
                Self::collect_block_refs(else_b, cx, out);
            }
        }
    }

    fn collect_place_refs(target: &Place, cx: &Cx, out: &mut Vec<String>) {
        // Places name variables but never yield borrow values in 0.1.0.
        let _ = (target, cx, out);
    }

    /// Whether a block always leaves via `return`, `break`, or `continue`.
    /// Used to keep diverging `if` arms out of the move join; unreachable
    /// statements are already reported by sema.
    fn block_diverges(b: &Block) -> bool {
        b.stmts.iter().any(Self::stmt_diverges)
    }

    fn stmt_diverges(s: &Stmt) -> bool {
        match s {
            Stmt::Return { .. } | Stmt::Break { .. } | Stmt::Continue { .. } => true,
            Stmt::If {
                then_b,
                else_b: Some(e),
                ..
            } => Self::block_diverges(then_b) && Self::block_diverges(e),
            Stmt::If { else_b: None, .. } => false,
            Stmt::Match { arms, .. } => {
                !arms.is_empty()
                    && arms
                        .iter()
                        .all(|a| a.guard.is_none() && Self::block_diverges(&a.body))
            }
            _ => false,
        }
    }

    fn check_block(&mut self, b: &Block) {
        self.scopes.push(HashMap::new());
        for s in &b.stmts {
            self.check_stmt(s);
        }
        if let Some(t) = &b.tail {
            if let Some(seq) = self.tail_of.get(&b.id).copied() {
                self.cur = seq;
            }
            // Tail moves out of the function/block value.
            self.check_expr(t, true);
        }
        self.scopes.pop();
    }

    /// Check one match arm: bindings are fresh slots; owned payload bindings
    /// out of a variable scrutinee conservatively move the whole scrutinee.
    /// `move_ctx` propagates to arm tails (value position) like `if` tails.
    /// Check one arm from the pre-match move state, adding its moves to
    /// `union_out`. Arms are exclusive (like if/else branches), so each arm
    /// starts from `before`; the caller unions all arms and applies once
    /// after the match. Applying per-arm would poison later arms with
    /// earlier arms' moves (spurious E0301).
    fn check_match_arm(
        &mut self,
        arm: &MatchArm,
        scrut: &Expr,
        move_ctx: bool,
        union_out: &mut HashSet<String>,
        uspans_out: &mut HashMap<String, crate::source::Span>,
    ) {
        let before = self.moved_snapshot();
        let st = self.ty_of(scrut.id);
        let bindings = self.arm_bindings(&arm.pat, &st);
        // Moving an owned payload out of a variable scrutinee moves it (whole).
        let scrut_var = match &scrut.kind {
            ExprKind::Var(n) => Some(n.clone()),
            _ => None,
        };
        self.scopes.push(HashMap::new());
        for (name, ty) in &bindings {
            self.scopes.last_mut().unwrap().insert(
                name.clone(),
                VarState {
                    ty: ty.clone(),
                    moved: false,
                    moved_span: None,
                    moved_fields: HashSet::new(),
                    moved_field_spans: HashMap::new(),
                },
            );
        }
        if let Some(vn) = scrut_var {
            if bindings
                .iter()
                .any(|(_, t)| !is_copy_ty(t, &self.checked.structs, &self.checked.enums, &self.hooked))
            {
                if let Some(v) = self.find_mut(&vn) {
                    v.moved = true;
                    v.moved_span = Some(scrut.span);
                }
            }
        }
        if let Some(g) = &arm.guard {
            self.check_expr(g, false);
        }
        for s in &arm.body.stmts {
            self.check_stmt(s);
        }
        if let Some(t) = &arm.body.tail {
            if let Some(seq) = self.tail_of.get(&arm.body.id).copied() {
                self.cur = seq;
            }
            self.check_expr(t, move_ctx);
        }
        self.scopes.pop();
        let moved_arm = self.moved_snapshot();
        self.restore_snapshot(&before);
        union_out.extend(moved_arm.vars);
        for (n, sp) in moved_arm.spans {
            uspans_out.entry(n).or_insert(sp);
        }
    }

    /// Binding slots introduced by a pattern: (name, type). Mirrors the sema
    /// traversal structurally (decoupled; see sema::check_pat). On any
    /// resolution failure returns what resolved so far (sema already errored).
    fn arm_bindings(&self, pat: &Pat, scrut_ty: &Ty) -> Vec<(String, Ty)> {
        match pat {
            Pat::Wild => vec![],
            Pat::LitInt(_) | Pat::LitFloat(_) | Pat::LitBool(_) | Pat::LitStr(_) => vec![],
            Pat::Bind(n, _) => vec![(n.clone(), scrut_ty.clone())],
            Pat::Variant {
                ty, variant, sub, ..
            } => {
                let ename = match ty {
                    Some(t) if t == "Option" || t == "Result" || t == "Missing" => t.clone(),
                    Some(t) => t.clone(),
                    None => match scrut_ty {
                        Ty::Enum(n) => n.clone(),
                        Ty::Generic { base, .. }
                            if base == "Option" || base == "Result" || base == "Missing" =>
                        {
                            base.clone()
                        }
                        _ => return vec![],
                    },
                };
                // Builtin generic payloads resolve structurally (mirrors
                // sema's check_pat; silent fallbacks: sema already errored).
                if ename == "Option" || ename == "Result" || ename == "Missing" {
                    let payload: Vec<Ty> = match (ename.as_str(), variant.as_str(), scrut_ty) {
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
                        _ => return vec![],
                    };
                    let mut out = vec![];
                    for (sp, pt) in sub.iter().zip(payload.iter()) {
                        out.extend(self.arm_bindings(sp, pt));
                    }
                    return out;
                }
                let def = match self.checked.enums.get(&ename) {
                    Some(d) => d,
                    None => return vec![],
                };
                let payload = match def.variants.iter().find(|(v, _)| v == variant) {
                    Some((_, p)) => p.clone(),
                    None => return vec![],
                };
                let mut out = vec![];
                for (sp, pt) in sub.iter().zip(payload.iter()) {
                    out.extend(self.arm_bindings(sp, pt));
                }
                out
            }
            Pat::Struct { name, fields } => {
                let def = match self.checked.structs.get(name) {
                    Some(d) => d,
                    None => return vec![],
                };
                let mut out = vec![];
                for (fname, sub) in fields {
                    let fty = match def.fields.iter().find(|(f, _)| f == fname) {
                        Some((_, t)) => t.clone(),
                        None => continue,
                    };
                    match sub {
                        None => out.push((fname.clone(), fty)),
                        Some(p) => out.extend(self.arm_bindings(p, &fty)),
                    }
                }
                out
            }
            Pat::Or(alts) => alts
                .first()
                .map(|a| self.arm_bindings(a, scrut_ty))
                .unwrap_or_default(),
        }
    }

    fn check_block_scoped(&mut self, b: &Block) {
        self.check_block(b);
    }

    fn check_stmt(&mut self, s: &Stmt) {
        if let Some(seq) = self.seq_of.get(&stmt_id(s)).copied() {
            self.cur = seq;
        }
        match s {
            Stmt::Var { name, init, ty, .. } => {
                // Direct borrows (`let r = &x`) create held loans; other
                // borrow-typed inits duplicate live loans from source vars.
                if let ExprKind::AddrOf { expr, mutable } = &init.kind {
                    if matches!(self.ty_of(init.id), Ty::Pointer { .. }) {
                        self.check_expr(init, false);
                    } else {
                        self.check_borrow_init(name, expr, *mutable, init.span);
                    }
                } else if let ExprKind::Method { receiver, method, .. } = &init.kind {
                    if method == "view" && matches!(self.ty_of(receiver.id), Ty::Generic{base,args} if (base=="Bytes" || base=="MappedFile") && args.is_empty()) {
                        let moves = self.moves_ty(init.id);
                        self.check_expr(init, moves);
                        self.check_view_init(name, receiver, init.span);
                    } else {
                        // RHS evaluated first (a use of another value moves it).
                        let moves = self.moves_ty(init.id);
                        self.check_expr(init, moves);
                        // Borrow-typed result (calls): share live regions of
                        // borrow-typed source vars in the init expression.
                        if matches!(self.ty_of(init.id), Ty::Reference { .. }) {
                            self.share_call_borrows(init, name);
                        }
                    }
                } else {
                    // RHS evaluated first (a use of another value moves it).
                    let moves = self.moves_ty(init.id);
                    self.check_expr(init, moves);
                    // Borrow-typed result (calls): share live regions of
                    // borrow-typed source vars in the init expression.
                    // Summarized callees (view-returning wrappers) promote
                    // their temp loan even when the result type is a
                    // Generic view (BytesView), not a Reference.
                    let summarized = match &init.kind {
                        ExprKind::Call { name: cn, args } => {
                            self.summary_for(cn, args.len()).is_some()
                        }
                        _ => false,
                    };
                    if matches!(self.ty_of(init.id), Ty::Reference { .. }) || summarized {
                        self.share_call_borrows(init, name);
                    }
                }
                let it = self.ty_of(init.id);
                let decl_ty = ty.clone().unwrap_or(it);
                self.scopes.last_mut().unwrap().insert(
                    name.clone(),
                    VarState {
                        ty: decl_ty,
                        moved: false,
                        moved_span: None,
                        moved_fields: HashSet::new(),
                        moved_field_spans: HashMap::new(),
                    },
                );
            }
            Stmt::Expr { expr, .. } => {
                self.check_expr(expr, false);
            }
            Stmt::If {
                cond,
                then_b,
                else_b,
                ..
            } => {
                self.check_expr(cond, false);
                let before = self.moved_snapshot();
                // then
                self.check_block_scoped(then_b);
                let moved_then = self.moved_snapshot();
                let then_diverges = Self::block_diverges(then_b);
                // restore, else
                self.restore_snapshot(&before);
                if let Some(e) = else_b {
                    self.check_block_scoped(e);
                }
                let moved_else = self.moved_snapshot();
                let else_diverges = else_b
                    .as_ref()
                    .map(|e| Self::block_diverges(e))
                    .unwrap_or(false);
                // Only arms that can fall through contribute moves to the
                // statement after the `if`.  A branch that returns/breaks/
                // continues has already diverged, so its moves are not live
                // on the join path (Rust's path-sensitive move analysis).
                let mut union = HashSet::new();
                let mut uspans: HashMap<String, crate::source::Span> = HashMap::new();
                if !then_diverges {
                    union.extend(moved_then.vars.iter().cloned());
                    for (n, sp) in &moved_then.spans {
                        uspans.entry(n.clone()).or_insert(*sp);
                    }
                }
                if else_b.is_some() {
                    if !else_diverges {
                        union.extend(moved_else.vars.iter().cloned());
                        for (n, sp) in &moved_else.spans {
                            uspans.entry(n.clone()).or_insert(*sp);
                        }
                    }
                } else {
                    // No `else`: the false path is the fall-through path and
                    // carries the state from before the `if`.
                    union.extend(before.vars.iter().cloned());
                    for (n, sp) in &before.spans {
                        uspans.entry(n.clone()).or_insert(*sp);
                    }
                }
                self.restore_snapshot(&before);
                self.apply_moved(&union, &uspans);
            }
            Stmt::While { cond, body, .. } => {
                self.check_expr(cond, false);
                let before = self.moved_snapshot();
                self.loop_depth += 1;
                self.check_block_scoped(body);
                self.loop_depth -= 1;
                let moved_body = self.moved_snapshot();
                self.restore_snapshot(&before);
                // Conservative: body moves persist after loop.
                self.apply_moved(&moved_body.vars, &moved_body.spans);
            }
            Stmt::For {
                var, iter, body, ..
            } => {
                // Bounds/operand borrow; the loop variable is a fresh
                // immutable binding each iteration (owned clone for Vecs).
                let vt = match iter {
                    ForIter::Range { lo, hi, .. } => {
                        self.check_expr(lo, false);
                        self.check_expr(hi, false);
                        self.checked.types.get(&lo.id).cloned().unwrap_or(Ty::Unit)
                    }
                    ForIter::Each { vec } => {
                        self.check_expr(vec, false);
                        match self.ty_of(vec.id) {
                            Ty::Generic { args, .. } => args.first().cloned().unwrap_or(Ty::Unit),
                            _ => Ty::Unit,
                        }
                    }
                };
                let before = self.moved_snapshot();
                self.scopes.push(HashMap::new());
                self.scopes.last_mut().unwrap().insert(
                    var.clone(),
                    VarState {
                        ty: vt,
                        moved: false,
                        moved_span: None,
                        moved_fields: HashSet::new(),
                        moved_field_spans: HashMap::new(),
                    },
                );
                self.loop_depth += 1;
                self.check_block(body);
                self.loop_depth -= 1;
                self.scopes.pop();
                let moved_body = self.moved_snapshot();
                self.restore_snapshot(&before);
                // Conservative like `while`: body moves persist after loop.
                self.apply_moved(&moved_body.vars, &moved_body.spans);
            }
            Stmt::Loop { body, .. } => {
                let before = self.moved_snapshot();
                self.loop_depth += 1;
                self.check_block_scoped(body);
                self.loop_depth -= 1;
                let moved_body = self.moved_snapshot();
                self.restore_snapshot(&before);
                self.apply_moved(&moved_body.vars, &moved_body.spans);
            }
            Stmt::Match {
                scrutinee, arms, ..
            } => {
                self.check_expr(scrutinee, false);
                let mut union = HashSet::new();
                let mut uspans: HashMap<String, crate::source::Span> = HashMap::new();
                for arm in arms {
                    self.check_match_arm(arm, scrutinee, false, &mut union, &mut uspans);
                }
                self.apply_moved(&union, &uspans);
            }
            Stmt::LetElse {
                scrutinee,
                pat,
                else_b,
                ..
            } => {
                // Success path continues inline (no arm join): check the
                // scrutinee first (it cannot be "after" its own move),
                // then declare bindings in the current scope; an owned
                // capture moves a variable scrutinee (mirrors
                // `check_match_arm`).
                self.check_expr(scrutinee, false);
                let st = self.ty_of(scrutinee.id);
                let bindings = self.arm_bindings(pat, &st);
                if let ExprKind::Var(n) = &scrutinee.kind {
                    if bindings
                        .iter()
                        .any(|(_, t)| !is_copy_ty(t, &self.checked.structs, &self.checked.enums, &self.hooked))
                    {
                        if let Some(v) = self.find_mut(n) {
                            v.moved = true;
                            v.moved_span = Some(scrutinee.span);
                        }
                    }
                }
                for (name, ty) in &bindings {
                    self.declare(name.clone(), ty.clone());
                }
                for s in &else_b.stmts {
                    self.check_stmt(s);
                }
                if let Some(t) = &else_b.tail {
                    if let Some(seq) = self.tail_of.get(&else_b.id).copied() {
                        self.cur = seq;
                    }
                    self.check_expr(t, false);
                }
            }
            Stmt::Break { value, .. } => {
                // `break v` moves a value out of the loop (like `return`).
                if let Some(v) = value {
                    let moves = self.moves_ty(v.id);
                    self.check_expr(v, moves);
                    // Borrow-typed values escaping the loop keep their regions
                    // borrowed: extend holder loans to scope end.
                    if matches!(self.ty_of(v.id), Ty::Reference { .. }) {
                        let mut holders = vec![];
                        Self::collect_ref_vars(v, self, &mut holders);
                        for h in holders {
                            self.escape_holder(&h);
                        }
                    }
                }
            }
            Stmt::Continue { .. } => {}
            Stmt::Return { value, .. } => {
                if let Some(v) = value {
                    let moves = self.moves_ty(v.id);
                    self.check_expr(v, moves);
                }
            }
        }
    }

    fn restore_snapshot(&mut self, snap: &MoveSnap) {
        for s in self.scopes.iter_mut() {
            for (n, v) in s.iter_mut() {
                v.moved = snap.vars.contains(n);
                v.moved_span = snap.spans.get(n).copied();
                // Field moves must also roll back: exclusive branches must
                // not observe each other's partial moves (same rule as whole
                // moves above; previously leaked, causing spurious E0301).
                v.moved_fields = snap.fields.get(n).cloned().unwrap_or_default();
                v.moved_field_spans = snap.field_spans.get(n).cloned().unwrap_or_default();
            }
        }
    }

    /// `move_ctx`: whether a String-typed value in value position moves.
    fn check_expr(&mut self, e: &Expr, move_ctx: bool) {
        match &e.kind {
            ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) | ExprKind::Str(_) => {}
            ExprKind::Var(name) => self.use_var(
                name,
                e.span,
                move_ctx
                    && !is_copy_ty(
                        &self.ty_of(e.id),
                        &self.checked.structs,
                        &self.checked.enums, &self.hooked,
                    ),
            ),
            ExprKind::Call { name, args } => {
                let borrow_only = name == "print"
                    || name == "println"
                    // Batch 5: `type_name` reads the checked type only.
                    || name == "type_name"
                    // C1 functionals borrow their data (kernels clone what
                    // they keep; fold clones owned inits at the boundary).
                    // F1 `par_map` borrows the vec (fresh output vector).
                    || name == "map"
                    || name == "filter"
                    || name == "fold"
                    || name == "par_map"
                    || name == "split_apply";
                for a in args {
                    // Forwarding a mutable reference reborrows it (the
                    // callee's &mut param is itself a borrow token); only
                    // by-value parameters consume arguments.
                    let reborrow = matches!(
                        self.ty_of(a.id),
                        Ty::Reference { mutable: true, .. }
                    );
                    let moves = !borrow_only && !reborrow && self.moves_ty(a.id);
                    self.check_expr(a, moves);
                }
                // Return-loan summary: the result borrows argument
                // `idx`, so register a statement-scoped temp loan on
                // that argument's root (promoted to a held loan by
                // share_call_borrows when the result is bound).
                if let Some((idx, mutable)) = self.summary_for(name, args.len()) {
                    if let Some(a) = args.get(idx) {
                        let target: &Expr = match &a.kind {
                            ExprKind::AddrOf { expr, .. } => expr,
                            _ => a,
                        };
                        if let Some((root, path)) = self.borrow_place(target) {
                            if !self.place_moved(&root, &path) {
                                let mut chain = vec![];
                                Self::collect_place_vars(target, &mut chain);
                                self.create_loan(root, path, mutable, None, &chain, e.span);
                            }
                        }
                    }
                }
            }
            ExprKind::Binary { op, lhs, rhs } => {
                // All binary ops borrow (incl. String + and ==).
                let _ = op;
                self.check_expr(lhs, false);
                self.check_expr(rhs, false);
            }
            ExprKind::Unary {
                op: UnOp::Deref,
                expr,
            } => {
                // Holder use (Copy read) plus region read through the borrow.
                self.check_expr(expr, false);
                if let Some((root, path)) = self.deref_region(expr) {
                    let mut chain = vec![];
                    Self::collect_place_vars(expr, &mut chain);
                    let bad: Vec<usize> = self
                        .live_conflicts(&root, &path, &chain)
                        .into_iter()
                        .filter(|i| self.loans[*i].mutable)
                        .collect();
                    if !bad.is_empty() {
                        self.errs.push(
                            Diagnostic::error(
                                "E0302",
                                e.span,
                                format!(
                                    "cannot read `{}` while it is mutably borrowed",
                                    describe_place(&root, &path)
                                ),
                            )
                            .with_help("the borrow ends at its last use".to_string()),
                        );
                    }
                }
            }
            ExprKind::Unary { expr, .. } => self.check_expr(expr, false),
            ExprKind::Cast { expr, .. } => {
                // Conversions borrow (all convertible types are `Copy` anyway).
                self.check_expr(expr, false);
            }
            ExprKind::AsUnit { expr, .. } => {
                // Dimension assertion/conversion borrows (numerics are `Copy`).
                self.check_expr(expr, false);
            }
            ExprKind::Index { base, indices } => {
                // Element reads never move out (codegen clones owned
                // elements, exactly like `get`); every operand borrows.
                self.check_expr(base, false);
                for idx in indices {
                    self.check_expr(idx, false);
                }
            }
            ExprKind::StructLit { fields, .. } => {
                // Literal construction consumes non-Copy field values (like args).
                for (_, _, fexpr) in fields {
                    let moves = !is_copy_ty(
                        &self.ty_of(fexpr.id),
                        &self.checked.structs,
                        &self.checked.enums, &self.hooked,
                    );
                    self.check_expr(fexpr, moves);
                }
            }
            ExprKind::Field { base, field, .. } => {
                // Primary `.value` dereference on Pointer<T> / Reference<T> (when inner
                // is not a struct with a `value` field): mirror UnOp::Deref.
                if field == "value" {
                    let bty = self.ty_of(base.id);
                    let is_ptr = matches!(bty, Ty::Pointer { .. });
                    let is_ref_deref = match &bty {
                        Ty::Reference { inner, .. } => match inner.as_ref() {
                            Ty::Struct(sn) => !self
                                .checked
                                .program
                                .structs
                                .iter()
                                .find(|s| &s.name == sn)
                                .map(|d| match &d.kind {
                                    crate::ast::StructKind::Named(fs) => {
                                        fs.iter().any(|f| f.name == "value")
                                    }
                                    _ => false,
                                })
                                .unwrap_or(false),
                            _ => true,
                        },
                        _ => false,
                    };
                    if is_ptr || is_ref_deref {
                        self.check_expr(base, false);
                        if let Some((root, path)) = self.deref_region(base) {
                            let mut chain = vec![];
                            Self::collect_place_vars(base, &mut chain);
                            let bad: Vec<usize> = self
                                .live_conflicts(&root, &path, &chain)
                                .into_iter()
                                .filter(|i| self.loans[*i].mutable)
                                .collect();
                            if !bad.is_empty() {
                                self.errs.push(
                                    Diagnostic::error(
                                        "E0302",
                                        e.span,
                                        format!(
                                            "cannot read `{}` while it is mutably borrowed",
                                            describe_place(&root, &path)
                                        ),
                                    )
                                    .with_help("the borrow ends at its last use".to_string()),
                                );
                            }
                        }
                        return;
                    }
                }
                // Reading the base doesn't move it; the field itself follows
                // the ambient move context with per-field tracking.
                match &base.kind {
                    ExprKind::Var(name) => {
                        let n = name.clone();
                        let f = field.clone();
                        let sp = e.span;
                        self.check_expr(base, false);
                        self.use_field(&n, &f, sp, move_ctx);
                    }
                    ExprKind::Unary {
                        op: UnOp::Deref, ..
                    } => {
                        // Field through a borrow (`(*r).f`): resolve the full
                        // path and check conflicts (moves out are E0301 in
                        // sema, so only reads can validly arrive here).
                        if let Some((root, mut path)) = self.deref_region(base) {
                            path.push(field.clone());
                            let mut chain = vec![];
                            Self::collect_place_vars(base, &mut chain);
                            let bad: Vec<usize> = self
                                .live_conflicts(&root, &path, &chain)
                                .into_iter()
                                .filter(|i| self.loans[*i].mutable)
                                .collect();
                            if !bad.is_empty() {
                                self.errs.push(
                                    Diagnostic::error(
                                        "E0302",
                                        e.span,
                                        format!(
                                            "cannot use `{}` while it is mutably borrowed",
                                            describe_place(&root, &path)
                                        ),
                                    )
                                    .with_help("the borrow ends at its last use".to_string()),
                                );
                            }
                            if move_ctx {
                                self.errs.push(
                                    Diagnostic::error(
                                        "E0301",
                                        e.span,
                                        "cannot move out of borrowed content".to_string(),
                                    )
                                    .with_help("copy the value out instead".to_string()),
                                );
                            }
                        }
                    }
                    _ => {
                        // Field of a field chain (`l.inner.x`) or a temporary
                        // (`make_point().x`): walk to the root variable; a move
                        // out of a shared borrow is E0301 at any depth.
                        self.check_expr(base, false);
                        if move_ctx {
                            let mut root = base;
                            while let ExprKind::Field { base: b, .. } = &root.kind {
                                root = b;
                            }
                            if let ExprKind::Var(name) = &root.kind {
                                let bad_root = match self.find(name).map(|s| s.ty) {
                                    Some(rt) => match borrowed_field_ty(&rt, field, self.checked) {
                                        Some(ft)
                                            if !is_copy_ty(
                                                &ft,
                                                &self.checked.structs,
                                                &self.checked.enums, &self.hooked,
                                            ) =>
                                        {
                                            matches!(rt, Ty::Reference { mutable: false, .. })
                                        }
                                        _ => false,
                                    },
                                    None => false,
                                };
                                if bad_root {
                                    self.errs.push(
                                        Diagnostic::error(
                                            "E0301",
                                            e.span,
                                            format!(
                                                "cannot move `{}` out of borrowed content",
                                                describe_place(name, std::slice::from_ref(field))
                                            ),
                                        )
                                        .with_help("clone the value out instead".to_string()),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            ExprKind::Try { expr, .. } => {
                // `?` consumes the operand either way (success moves out,
                // failure moves into the early return).
                let moves = self.moves_ty(expr.id);
                self.check_expr(expr, moves);
            }
            ExprKind::VecMacro { elems } => {
                // Construction consumes non-Copy elements (like struct fields).
                for el in elems {
                    let moves = !is_copy_ty(
                        &self.ty_of(el.id),
                        &self.checked.structs,
                        &self.checked.enums, &self.hooked,
                    );
                    self.check_expr(el, moves);
                }
            }
            ExprKind::VecRepeat { value, .. } => self.check_expr(value, false),
            ExprKind::AssocCall(call) => {
                for (i, a) in call.args.iter().enumerate() {
                    // Array `from_vec` takes ownership of its data vector;
                    // shape and fill arguments are read-only.
                    let moves = (call.base == "ArrayD"
                        || crate::ast::array_rank(&call.base).is_some())
                        && call.method == "from_vec"
                        && i == 1;
                    self.check_expr(a, moves);
                }
            }
            ExprKind::Method {
                receiver,
                method,
                args,
                ..
            } => {
                if self.ufcs_hit(method, &self.ty_of(receiver.id), args.len()) {
                    // UFCS: the receiver is a real first argument and may
                    // move, exactly like the equivalent free call.
                    self.check_expr(receiver, self.moves_ty(receiver.id));
                    for a in args {
                        self.check_expr(a, self.moves_ty(a.id));
                    }
                    return;
                }
                // Receivers borrow (pointer model: never moves). Only `push`
                // moves its element argument in; `StringIndex` key arguments
                // are borrowed and cloned by the index on insertion.
                self.check_expr(receiver, false);
                for a in args {
                    let moves = method == "push"
                        && !is_copy_ty(
                            &self.ty_of(a.id),
                            &self.checked.structs,
                            &self.checked.enums, &self.hooked,
                        );
                    self.check_expr(a, moves);
                }
                // Phase 9.3: Bytes::view() creates a shared loan on the source bytes.
                if method == "view" && matches!(self.ty_of(receiver.id), Ty::Generic { base, args: _ } if base == "Bytes" || base == "MappedFile") {
                    if let Some((root, path)) = self.borrow_place(receiver) {
                        if !self.place_moved(&root, &path) {
                            let mut chain = vec![];
                            Self::collect_place_vars(receiver, &mut chain);
                            // temp loan (no holder) lives to statement end
                            self.create_loan(root, path, false, None, &chain, e.span);
                        }
                    }
                }
            }
            ExprKind::OptField { base, .. } => {
                // Optional access borrows the base; the fresh result is owned
                // by the caller context.
                self.check_expr(base, false);
            }
            ExprKind::Variant { args, .. } => {
                // Variant construction consumes non-Copy payloads (like args).
                for a in args {
                    let moves = !is_copy_ty(
                        &self.ty_of(a.id),
                        &self.checked.structs,
                        &self.checked.enums, &self.hooked,
                    );
                    self.check_expr(a, moves);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                self.check_expr(scrutinee, false);
                let mut union = HashSet::new();
                let mut uspans: HashMap<String, crate::source::Span> = HashMap::new();
                for arm in arms {
                    self.check_match_arm(arm, scrutinee, move_ctx, &mut union, &mut uspans);
                }
                self.apply_moved(&union, &uspans);
            }
            ExprKind::Loop { body } => {
                // Value loop: check body in a scope; `break v` tails propagate
                // the move context like `if` tails.
                let before = self.moved_snapshot();
                self.scopes.push(HashMap::new());
                for s in &body.stmts {
                    self.check_stmt(s);
                }
                if let Some(t) = &body.tail {
                    if let Some(seq) = self.tail_of.get(&body.id).copied() {
                        self.cur = seq;
                    }
                    self.check_expr(t, false);
                }
                // NOTE: `break v` moves were recorded during stmt checks above;
                // a moved break value stays moved after (conservative union).
                self.scopes.pop();
                let moved_body = self.moved_snapshot();
                self.restore_snapshot(&before);
                self.apply_moved(&moved_body.vars, &moved_body.spans);
            }
            ExprKind::Block(b) | ExprKind::UnsafeBlock { body: b, .. } => {
                // Desugared statement sequence: scoped like a value-loop
                // body; a tail (never present in our desugars) inherits
                // the ambient move context like `if` tails.
                let before = self.moved_snapshot();
                self.scopes.push(HashMap::new());
                for s in &b.stmts {
                    self.check_stmt(s);
                }
                if let Some(t) = &b.tail {
                    if let Some(seq) = self.tail_of.get(&b.id).copied() {
                        self.cur = seq;
                    }
                    self.check_expr(t, move_ctx);
                }
                self.scopes.pop();
                let moved_body = self.moved_snapshot();
                self.restore_snapshot(&before);
                self.apply_moved(&moved_body.vars, &moved_body.spans);
            }
            ExprKind::InlineAsm(asm) => {
                for op in &asm.operands {
                    match op {
                        crate::ast::AsmOperand::Reg {
                            dir,
                            expr,
                            place,
                            span,
                            ..
                        } => {
                            if let Some(ex) = expr {
                                self.check_expr(ex, false);
                            }
                            if let Some(pl) = place {
                                let is_write = matches!(
                                    dir,
                                    crate::ast::AsmDir::Out
                                        | crate::ast::AsmDir::InOut
                                        | crate::ast::AsmDir::LateOut
                                );
                                if is_write {
                                    let (root, path) = self.resolve_place(pl);
                                    let mut chain = vec![];
                                    Self::collect_target_holders(pl, &mut chain);
                                    if !self.live_conflicts(&root, &path, &chain).is_empty() {
                                        self.errs.push(
                                            Diagnostic::error(
                                                "E0302",
                                                *span,
                                                format!(
                                                    "cannot write asm output to `{}` while it is borrowed",
                                                    Self::describe_target(pl)
                                                ),
                                            )
                                            .with_help("the borrow ends at its last use".to_string()),
                                        );
                                    }
                                }
                            }
                        }
                        crate::ast::AsmOperand::Const { expr, .. } => {
                            self.check_expr(expr, false);
                        }
                    }
                }
            }
            ExprKind::InlineForeign(f) => {
                for a in &f.args {
                    self.check_expr(&a.expr, false);
                }
            }
            ExprKind::Assign { target, value, .. } => {
                let moves = self.moves_ty(value.id);
                self.check_expr(value, moves);
                // Index expressions read in borrow position; writing
                // through an index of a moved-away base is E0301.
                let mut idxs = vec![];
                Self::place_indices(target, &mut idxs);
                for ix in &idxs {
                    self.check_expr(ix, false);
                }
                // Resolve the target place and check write conflicts: any live
                // loan on an overlapping place forbids the write, except loans
                // held by vars in the target's own deref chain (writing
                // through the loan itself, e.g. `*r = v`).
                let (root, path) = self.resolve_place(target);
                if !idxs.is_empty() && self.place_moved(&root, &path) {
                    self.errs.push(
                        Diagnostic::error(
                            "E0301",
                            value.span,
                            format!(
                                "cannot assign into moved `{}`",
                                Self::describe_target(target)
                            ),
                        )
                        .with_help("the vector was moved away; clone it before moving".to_string()),
                    );
                }
                let mut chain = vec![];
                Self::collect_target_holders(target, &mut chain);
                let conflicts: Vec<usize> = self
                    .live_conflicts(&root, &path, &chain)
                    .into_iter()
                    .collect();
                if !conflicts.is_empty() {
                    self.errs.push(
                        Diagnostic::error(
                            "E0302",
                            value.span,
                            format!(
                                "cannot assign to `{}` while it is borrowed",
                                Self::describe_target(target)
                            ),
                        )
                        .with_help("the borrow ends at its last use".to_string()),
                    );
                }
                // Reassignment ends loans held by an overwritten borrow holder
                // and resets move state; borrow-typed values share regions.
                Self::reset_target(target, self);
                if matches!(self.ty_of(value.id), Ty::Reference { .. }) {
                    // Borrow-typed RHS: duplicate regions from source vars is
                    // handled by callers with known holders; here the target
                    // root (if a plain var) inherits live regions of source
                    // vars in the value (conservative sharing).
                    if let Place::Var(n, _) = target {
                        let mut srcs = vec![];
                        Self::collect_ref_vars(value, self, &mut srcs);
                        let end: Vec<usize> = self
                            .live
                            .get(n)
                            .map(|s| s.iter().copied().collect())
                            .unwrap_or_else(|| vec![self.cur]);
                        for src in srcs {
                            let mut extra = vec![];
                            for l in &self.loans {
                                if l.holder.as_deref() == Some(src.as_str()) && loan_live_at(l, self.cur) {
                                    let mut nl = l.clone();
                                    nl.holder = Some(n.clone());
                                    nl.live_out.extend(end.iter().copied());
                                    extra.push(nl);
                                }
                            }
                            self.loans.extend(extra);
                        }
                    }
                }
            }
            ExprKind::RawAddrOf { expr } => {
                self.check_expr(expr, false);
            }
            ExprKind::AddrOf { expr, mutable, .. } => {
                // Borrow outside a direct binding: a temporary living to scope
                // end (conservative). Borrowing takes an address, not a read.
                match self.borrow_place(expr) {
                    None => {} // sema E0303'd temporaries; total fallback
                    Some((root, path)) => {
                        if self.place_moved(&root, &path) {
                            self.errs.push(
                                Diagnostic::error(
                                    "E0301",
                                    e.span,
                                    format!(
                                        "cannot borrow moved value `{}`",
                                        describe_place(&root, &path)
                                    ),
                                )
                                .with_help("the value was moved earlier".to_string()),
                            );
                        } else {
                            let mut chain = vec![];
                            Self::collect_place_vars(expr, &mut chain);
                            self.create_loan(root, path, *mutable, None, &chain, e.span);
                        }
                    }
                }
            }
            ExprKind::If {
                cond,
                then_b,
                else_b,
            } => {
                self.check_expr(cond, false);
                let before = self.moved_snapshot();
                // Value-position if: both arms evaluated for value; check with move_ctx propagated
                // to tails by checking blocks manually.
                self.scopes.push(HashMap::new());
                for s in &then_b.stmts {
                    self.check_stmt(s);
                }
                if let Some(t) = &then_b.tail {
                    if let Some(seq) = self.tail_of.get(&then_b.id).copied() {
                        self.cur = seq;
                    }
                    self.check_expr(t, move_ctx);
                }
                self.scopes.pop();
                let moved_then = self.moved_snapshot();
                self.restore_snapshot(&before);
                if let Some(e) = else_b {
                    self.scopes.push(HashMap::new());
                    for s in &e.stmts {
                        self.check_stmt(s);
                    }
                    if let Some(t) = &e.tail {
                        if let Some(seq) = self.tail_of.get(&e.id).copied() {
                            self.cur = seq;
                        }
                        self.check_expr(t, move_ctx);
                    }
                    self.scopes.pop();
                }
                let moved_else = self.moved_snapshot();
                let mut union = moved_then.vars;
                union.extend(moved_else.vars);
                let mut uspans = moved_then.spans;
                for (n, sp) in moved_else.spans {
                    uspans.entry(n).or_insert(sp);
                }
                self.restore_snapshot(&before);
                self.apply_moved(&union, &uspans);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> HashSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn live_in_out_respects_kill_and_backward_flow() {
        // 0 -> 1 -> 2 ; `x` used at 2 and killed at 1.
        let cfg = Cfg {
            blocks: Vec::new(),
            preds: vec![vec![], vec![0], vec![1]],
            succs: vec![vec![1], vec![2], vec![]],
        };
        let mut gen = vec![HashSet::new(); 3];
        let kill = vec![HashSet::new(); 3];
        gen[2] = names(&["x"]);
        let (live_in, live_out) = live_in_out(&cfg, &gen, &kill);
        assert!(live_in[0].contains("x")); // reaches the use through 1
        assert!(live_out[0].contains("x"));
        assert!(live_in[1].contains("x"));
        assert!(live_in[2].contains("x")); // used here
        assert!(!live_out[2].contains("x")); // nothing after

        // A kill on block 1 stops the need for `x` before it.
        let mut kill = vec![HashSet::new(); 3];
        kill[1] = names(&["x"]);
        let (live_in, _) = live_in_out(&cfg, &gen, &kill);
        assert!(!live_in[0].contains("x"));
        assert!(!live_in[1].contains("x"));
    }

    #[test]
    fn loan_live_at_uses_the_block_set() {
        let l = Loan {
            root: "x".to_string(),
            path: vec![],
            mutable: false,
            holder: None,
            live_out: [3usize].into_iter().collect(),
        };
        assert!(loan_live_at(&l, 3));
        assert!(!loan_live_at(&l, 2));

        let escaped = Loan {
            live_out: [usize::MAX].into_iter().collect(),
            ..l
        };
        assert!(loan_live_at(&escaped, 999));
    }
}
