use crate::ast::*;
use crate::diag::Diagnostic;
use crate::source::Span;
use crate::token::{Tok, Token};

/// Maximum recursive-descent nesting for expressions, types, patterns,
/// statements, blocks, and prefix operators. User input is untrusted: a
/// depth budget turns a native stack overflow into a normal E0006. The
/// value stays safe on the 2 MiB stacks Rust uses for test threads in
/// debug builds, where parser frames are largest.
const MAX_PARSE_DEPTH: u32 = 64;

/// Recursive-descent parser + precedence climbing. Deferred constructs are
/// lexed but rejected here with controlled E0800 (never silently accepted).
pub struct Parser {
    toks: Vec<Token>,
    pos: usize,
    errs: Vec<Diagnostic>,
    next_id: NodeId,
    /// Current recursive-descent nesting (see `with_depth`).
    depth: u32,
    /// Counter for hygienic `$tN` temporaries in desugars (`$` is not an
    /// identifier character, so these cannot collide with user names).
    tmp: u32,
    /// Spliced statements from multi-statement desugars (struct
    /// destructuring): drained into the enclosing statement list right
    /// after the returned statement, so bindings join the same scope.
    pending: Vec<Stmt>,
    pending_items: Vec<Item>,
    /// Struct literals forbidden here (condition/scrutinee positions where
    /// `{` opens a block - Rust's rule; parens re-allow, see LParen arm).
    no_struct: u32,
    /// Non-fatal parse-time warnings (numeric suffix deprecation, W1006).
    /// Carried on the parsed `Program` and surfaced by the pipeline.
    warns: Vec<Diagnostic>,
    /// Entry mode (imp/exp/auto), used to promote W1007 to E0011.
    mode: crate::ast::Mode,
}

impl Parser {
    pub fn new(toks: Vec<Token>) -> Self {
        Self {
            toks,
            pos: 0,
            errs: vec![],
            next_id: 1,
            depth: 0,
            tmp: 0,
            pending: vec![],
            pending_items: vec![],
            no_struct: 0,
            warns: vec![],
            mode: crate::ast::Mode::Auto,
        }
    }

    pub fn parse(mut self) -> (Option<Program>, Vec<Diagnostic>) {
        self.skip_nls();
        // Optional `mode imp;` / `mode exp;` header (script vs strict entry
        // rules). Contextual: only the file's first two tokens count, so
        // `mode` stays a legal identifier everywhere else.
        let mut mode = Mode::Auto;
        // Optional `prelude;` header (imp data-scripting imports); allowed
        // on either side of `mode`, contextual like `mode` itself: only a
        // `prelude` immediately followed by `;` counts as the header.
        let mut prelude = false;
        if self.at_ident("prelude")
            && matches!(
                self.toks.get(self.pos + 1).map(|t| &t.kind),
                Some(Tok::Semi)
            )
        {
            self.bump();
            self.bump();
            prelude = true;
            self.skip_nls();
        }
        if self.at_ident("mode")
            && matches!(
                self.toks.get(self.pos + 1).map(|t| &t.kind),
                Some(Tok::Ident(n)) if n == "imp" || n == "exp"
            )
        {
            let mspan = self.cur_span();
            self.bump();
            mode = if self.at_ident("exp") {
                Mode::Exp
            } else {
                Mode::Imp
            };
            self.bump();
            if self.expect_semi("mode header").is_none() {
                return (None, self.errs);
            }
            self.mode = mode;
            let _ = mspan;
            self.skip_nls();
        }
        // Optional `prelude;` after `mode` (either order allowed).
        if !prelude
            && self.at_ident("prelude")
            && matches!(
                self.toks.get(self.pos + 1).map(|t| &t.kind),
                Some(Tok::Semi)
            )
        {
            self.bump();
            self.bump();
            prelude = true;
            self.skip_nls();
        }
        // Optional `module a.b.c;`
        let mut module = None;
        if self.at_ident("module") {
            let start = self.cur_span().start;
            self.bump();
            let mut path = String::new();
            loop {
                match self.cur().clone() {
                    Tok::Ident(name) => {
                        if !path.is_empty() {
                            path.push('.');
                        }
                        path.push_str(&name);
                        self.bump();
                    }
                    _ => {
                        self.err("E0005", "expected module path segment");
                        break;
                    }
                }
                if matches!(self.cur(), Tok::Dot) {
                    self.bump();
                } else {
                    break;
                }
            }
            if self.expect_semi("module declaration").is_none() {
                return (None, self.errs);
            }
            let _ = start;
            module = Some(path);
            self.skip_nls();
        }
        let mut funs = vec![];
        let mut structs = vec![];
        let mut enums = vec![];
        let mut globals = vec![];
        let mut regions = vec![];
        let mut foreign_decls = vec![];
        let mut foreign_items = vec![];
        let mut imports = vec![];
        let mut top = vec![];
        let prog_start = module
            .as_ref()
            .map(|_| 0)
            .unwrap_or_else(|| self.cur_span().start);
        while !matches!(self.cur(), Tok::Eof) {
            self.skip_nls();
            if matches!(self.cur(), Tok::Eof) {
                break;
            }
            let entry = self.pos;
            let saved_errs = self.errs.len();
            // Item-start is judged at the entry token (before the speculative
            // item parse moves `pos` into the broken construct).
            let entry_is_item = self.at_item_start();
            match self.parse_item() {
                Some(Item::Fun(f)) => funs.push(f),
                Some(Item::Struct(d)) => structs.push(d),
                Some(Item::Enum(d)) => enums.push(d),
                Some(Item::Global(g)) => globals.push(g),
                Some(Item::Region(r)) => regions.push(r),
                Some(Item::ForeignDecl(fd)) => {
                    foreign_decls.push(fd);
                    while let Some(extra) = self.pending_items.pop() {
                        if let Item::ForeignDecl(fd) = extra { foreign_decls.push(fd); }
                    }
                }
                Some(Item::Foreign(fi)) => foreign_items.push(fi),
                Some(Item::Import(i)) => imports.push(i),
                None => {
                    // Not an item: maybe a top-level script statement - but
                    // only when the token cannot start an item. A broken
                    // `fun`/`struct`/`enum`/`import`/etc must recover as a
                    // broken item (baseline); rewinding those to entry would
                    // re-parse their fragments as statements and swallow the
                    // real error (e.g. `if (x = 2)` inside a broken `fun`).
                    if entry_is_item {
                        self.recover();
                        if self.pos == entry {
                            // Recovery made no progress; force-advance to avoid stalling.
                            self.bump();
                        }
                        // Keep the item's own diagnostics (do not fall through
                        // to statement parsing).
                    } else {
                        // Rewind past the speculative item parse (its generic
                        // E0005 is discarded) and try a statement instead.
                        self.pos = entry;
                        self.errs.truncate(saved_errs);
                        let stmt_pos = self.pos;
                        let stmt_errs = self.errs.len();
                        match self.parse_stmt() {
                            Some(ParsedStmt::Stmt(s)) => {
                                if mode == Mode::Exp {
                                    self.err_at(
                                    "E0604",
                                    stmt_span(&s),
                                    "top-level statements need imp mode (this file declares `mode exp`)",
                                );
                                }
                                top.push(s);
                                top.append(&mut self.pending);
                            }
                            Some(ParsedStmt::Bare(e, espan)) => {
                                if mode == Mode::Exp {
                                    self.err_at(
                                    "E0604",
                                    espan,
                                    "top-level statements need imp mode (this file declares `mode exp`)",
                                );
                                }
                                // Bare tail: consume a `;` like block bodies do;
                                // newlines are skipped by the loop head.
                                // Postfix `if`/`unless` (A2): `Bare` returns
                                // with pos directly after the expression, so
                                // a same-line `if`/`unless` is postfix; any
                                // newline would surface as `Nl` first.
                                let wrapped = match self.parse_postfix_cond(espan) {
                                    Some(Some(cond)) => {
                                        let end = cond.span.end;
                                        Stmt::If {
                                            id: self.fresh(),
                                            cond,
                                            then_b: Box::new(Block {
                                                id: self.fresh(),
                                                stmts: vec![Stmt::Expr {
                                                    id: self.fresh(),
                                                    expr: e,
                                                    span: espan,
                                                }],
                                                tail: None,
                                                span: espan,
                                            }),
                                            else_b: None,
                                            span: Span::new(espan.start, end),
                                        }
                                    }
                                    Some(None) => Stmt::Expr {
                                        id: self.fresh(),
                                        expr: e,
                                        span: espan,
                                    },
                                    None => {
                                        self.recover();
                                        if self.pos == entry {
                                            self.bump();
                                        }
                                        self.skip_nls();
                                        continue;
                                    }
                                };
                                self.skip_nls();
                                if matches!(self.cur(), Tok::Semi) {
                                    self.bump();
                                }
                                top.push(wrapped);
                            }
                            None => {
                                self.pos = stmt_pos;
                                if self.errs.len() == stmt_errs {
                                    // Statement failed without a diagnostic;
                                    // say so instead of skipping silently.
                                    self.err_at(
                                        "E0005",
                                        self.cur_span(),
                                        "expected a top-level statement",
                                    );
                                }
                                self.recover();
                                if self.pos == entry {
                                    // Recovery made no progress; force-advance to avoid stalling.
                                    self.bump();
                                }
                            }
                        }
                    }
                }
            }
            self.skip_nls();
        }
        let end = self.cur_span().end;
        if !self.errs.is_empty() {
            return (None, self.errs);
        }
        (
            Some(Program {
                module,
                imports,
                funs,
                structs,
                enums,
                globals,
                regions,
                foreign_decls,
                foreign_items,
                top,
                mode,
                prelude,
                span: Span::new(prog_start, end),
                warnings: std::mem::take(&mut self.warns),
            }),
            vec![],
        )
    }

    // ---------- items ----------

    fn parse_item(&mut self) -> Option<Item> {
        // Item attributes: only `[cfg(feature = "name")]` gates (Batch 7,
        // all listed features must hold); anything else stays E0800.
        let mut cfgs: Vec<String> = vec![];
        while matches!(self.cur(), Tok::LBracket) {
            // ambiguous with indexing; at item level treat as attribute
            let start = self.cur_span().start;
            self.bump();
            self.skip_nls();
            let name = match self.cur().clone() {
                Tok::Ident(n) => {
                    self.bump();
                    n
                }
                _ => {
                    self.err("E0005", "expected an attribute name");
                    self.skip_balanced(Tok::LBracket, Tok::RBracket);
                    self.skip_nls();
                    continue;
                }
            };
            if name != "cfg" {
                self.err_at(
                    "E0800",
                    Span::new(start, self.cur_span().end),
                    format!("unknown attribute `{}` (only `cfg` is supported)", name),
                );
                self.skip_balanced(Tok::LBracket, Tok::RBracket);
                self.skip_nls();
                continue;
            }
            if !matches!(self.cur(), Tok::LParen) {
                self.err("E0005", "expected `(feature = name)` after `cfg`");
                self.skip_balanced(Tok::LBracket, Tok::RBracket);
                self.skip_nls();
                continue;
            }
            self.bump();
            self.skip_nls();
            let key = match self.cur().clone() {
                Tok::Ident(k) => {
                    self.bump();
                    k
                }
                _ => {
                    self.err("E0005", "expected `feature` in `cfg`");
                    String::new()
                }
            };
            if !matches!(self.cur(), Tok::Eq) {
                self.err("E0005", "expected `=` in `cfg(feature = name)`");
            } else {
                self.bump();
            }
            self.skip_nls();
            match self.cur().clone() {
                Tok::StrLit(v) => {
                    self.bump();
                    if key == "feature" {
                        cfgs.push(v);
                    } else if key == "arch" {
                        cfgs.push(format!("arch:{}", v));
                    } else {
                        self.err("E0005", "expected `feature` or `arch` in `cfg`");
                    }
                }
                _ => self.err("E0005", "expected a feature name string in `cfg`"),
            }
            self.skip_nls();
            if !matches!(self.cur(), Tok::RParen) {
                self.err("E0005", "expected `)` to close `cfg`");
            } else {
                self.bump();
            }
            self.skip_nls();
            if !matches!(self.cur(), Tok::RBracket) {
                self.err("E0005", "expected `]` to close the attribute");
            } else {
                self.bump();
            }
            self.skip_nls();
        }
        let is_pub = matches!(self.cur(), Tok::Pub);
        if is_pub {
            self.bump();
        }
        // `func` was removed: declarations are `fun name(...): Ret`.
        // Report and recover by treating it as `fun`.
        if matches!(self.cur(), Tok::Ident(n) if n == "func") {
            let sp = self.cur_span();
            self.err_at(
                "E0005",
                sp,
                "the `func` spelling was removed; use `fun name(args): Ret`",
            );
            self.toks[self.pos].kind = Tok::Fun;
        }
        let mut is_unsafe = false;
        if matches!(self.cur(), Tok::Unsafe) {
            is_unsafe = true;
            self.bump();
            self.skip_nls();
        }
        let mut item = match self.cur().clone() {
            Tok::Ident(lang) if is_unsafe && (lang == "rust" || lang == "kotlin") => {
                let start = self.prev_span().start;
                self.bump();
                self.skip_nls();
                let safety = self.parse_safety_clause();
                if safety.is_none() {
                    self.warn_unsafe(Span::new(start, start + 4));
                }
                if let Tok::ForeignBody(body) = self.cur().clone() {
                    let end = self.cur_span().end;
                    self.bump();
                    Some(Item::Foreign(ForeignItem {
                        id: self.fresh(),
                        lang: if lang == "rust" {
                            ForeignLang::Rust
                        } else {
                            ForeignLang::Kotlin
                        },
                        body,
                        span: Span::new(start, end),
                        module: String::new(),
                        cfg: vec![],
                        safety,
                    }))
                } else {
                    self.err(
                        "E0005",
                        format!("expected `{{ ... }}` after `unsafe {}`", lang),
                    );
                    None
                }
            }
            Tok::Fun => {
                if is_unsafe {
                    self.err("E0800", "`unsafe` is not yet supported in Cremona 0.1.0");
                }
                self.parse_fun(is_pub).map(Item::Fun)
            }
            Tok::Struct => {
                if is_unsafe {
                    self.err("E0800", "`unsafe` is not yet supported in Cremona 0.1.0");
                }
                self.parse_struct(is_pub).map(Item::Struct)
            }
            Tok::Enum => {
                if is_unsafe {
                    self.err("E0800", "`unsafe` is not yet supported in Cremona 0.1.0");
                }
                self.parse_enum(is_pub).map(Item::Enum)
            }
            Tok::Extern => {
                self.err(
                    "E0800",
                    "`extern` declarations are not yet supported in Cremona 0.1.0 (use `foreign \"C\" { ... }`)",
                );
                None
            }
            Tok::Trait
            | Tok::Impl
            | Tok::Type
            | Tok::Const
            | Tok::Static
            | Tok::Defer
            | Tok::Use
            | Tok::Where
            | Tok::When
            | Tok::Dyn
            | Tok::Move
            | Tok::Mut
            | Tok::Ref
            | Tok::In
            | Tok::Self_
            | Tok::SelfTy
            | Tok::Let => {
                self.err(
                    "E0800",
                    "this construct is not yet supported in Cremona 0.1.0",
                );
                None
            }
            Tok::Ident(w) if w == "import" => self.parse_import(is_pub).map(Item::Import),
            Tok::Ident(w) if w == "global" && self.looks_like_global() => {
                self.parse_global(is_pub).map(Item::Global)
            }
            Tok::Ident(w) if w == "region" => self.parse_region().map(Item::Region),
            Tok::Ident(w) if w == "foreign" => self.parse_foreign(is_pub),
            Tok::Ident(w) if w == "module" => {
                self.err(
                    "E0005",
                    "`module` must be the first declaration in the file",
                );
                None
            }
            _ => {
                let msg = format!("expected `fun` declaration, found {}", describe(self.cur()));
                self.err("E0005", msg);
                None
            }
        };
        if !cfgs.is_empty() {
            match &mut item {
                Some(Item::Fun(f)) => f.cfg = cfgs.clone(),
                Some(Item::Struct(d)) => d.cfg = cfgs.clone(),
                Some(Item::Enum(d)) => d.cfg = cfgs.clone(),
                Some(Item::Foreign(fi)) => fi.cfg = cfgs.clone(),
                Some(Item::Global(g)) => g.cfg = cfgs.clone(),
                _ => {
                    self.err(
                        "E0005",
                        "`cfg` gates `fun`/`struct`/`enum`/`global`/foreign items only",
                    );
                }
            }
        }
        item
    }

    /// `import a::b::load;`, `import a::b::load as ld;`,
    /// `import a::b::{x, y as z};`. `::` and `.` are equivalent separators;
    /// globs are E0800; `pub import` (re-export) is E0800.
    fn parse_import(&mut self, is_pub: bool) -> Option<ImportDecl> {
        let start = self.cur_span().start;
        self.bump(); // import
        if is_pub {
            self.err(
                "E0800",
                "re-exports (`pub import`) are not yet supported in Cremona 0.1.0",
            );
        }
        let mut path = vec![];
        loop {
            match self.cur().clone() {
                Tok::Ident(name) => {
                    path.push(name);
                    self.bump();
                }
                _ => {
                    self.err("E0005", "expected module path segment in `import`");
                    return None;
                }
            }
            if matches!(self.cur(), Tok::ColonColon | Tok::Dot) {
                self.bump();
                // `import a::b::{x, y};` - brace list after a separator.
                if matches!(self.cur(), Tok::LBrace) {
                    return self.parse_import_braces(start, path);
                }
                if matches!(self.cur(), Tok::Star) {
                    self.err(
                        "E0800",
                        "glob imports (`*`) are not yet supported in Cremona 0.1.0",
                    );
                    return None;
                }
                continue;
            }
            break;
        }
        if path.len() < 2 {
            self.err(
                "E0005",
                "`import` needs a module path and an item (`import mod::Item`)",
            );
            return None;
        }
        let span = self.cur_span();
        let name = path.pop().unwrap();
        let mut alias = None;
        if matches!(self.cur(), Tok::As) {
            self.bump();
            match self.expect_ident("alias after `as`") {
                Some((a, _)) => alias = Some(a),
                None => return None,
            }
        }
        self.expect_separator("import declaration")?;
        let end = self.prev_span().end;
        Some(ImportDecl {
            path,
            items: vec![ImportItem { name, alias, span }],
            from: String::new(),
            span: Span::new(start, end),
        })
    }

    /// `{x, y as z}` tail of `import a::b::{...};` (`path` already parsed).
    fn parse_import_braces(&mut self, start: usize, path: Vec<String>) -> Option<ImportDecl> {
        self.bump(); // {
        let mut items = vec![];
        loop {
            self.skip_nls();
            if matches!(self.cur(), Tok::RBrace) {
                self.bump();
                break;
            }
            if matches!(self.cur(), Tok::Star) {
                self.err(
                    "E0800",
                    "glob imports (`*`) are not yet supported in Cremona 0.1.0",
                );
                return None;
            }
            let (name, nspan) = self.expect_ident("imported name")?;
            let mut alias = None;
            if matches!(self.cur(), Tok::As) {
                self.bump();
                match self.expect_ident("alias after `as`") {
                    Some((a, _)) => alias = Some(a),
                    None => return None,
                }
            }
            items.push(ImportItem {
                name,
                alias,
                span: nspan,
            });
            self.skip_nls();
            match self.cur() {
                Tok::Comma => {
                    self.bump();
                }
                Tok::RBrace => {}
                _ => {
                    self.err("E0005", "expected `,` or `}` in import list");
                    return None;
                }
            }
        }
        if items.is_empty() {
            self.err("E0005", "`import {...}` needs at least one name");
            return None;
        }
        self.expect_separator("import declaration")?;
        let end = self.prev_span().end;
        Some(ImportDecl {
            path,
            items,
            from: String::new(),
            span: Span::new(start, end),
        })
    }

    /// Contextual `global`: `global var NAME :`. Keeps `global` usable as
    /// an ordinary identifier elsewhere.
    fn looks_like_global(&self) -> bool {
        let kind = |k: usize| self.toks.get(k).map(|t| &t.kind);
        let mut j = self.pos + 1;
        while matches!(kind(j), Some(Tok::Nl)) {
            j += 1;
        }
        let is_var = matches!(kind(j), Some(Tok::Var));
        let is_legacy_val = matches!(kind(j), Some(Tok::Ident(s)) if s == "val");
        if !is_var && !is_legacy_val {
            return false;
        }
        j += 1;
        while matches!(kind(j), Some(Tok::Nl)) {
            j += 1;
        }
        if !matches!(kind(j), Some(Tok::Ident(_))) {
            return false;
        }
        j += 1;
        while matches!(kind(j), Some(Tok::Nl)) {
            j += 1;
        }
        matches!(kind(j), Some(Tok::Colon))
    }

    /// `foreign "C" { fun name(params) -> T; ... }`. No body; emit `extern`.
    fn parse_foreign(&mut self, _is_pub: bool) -> Option<Item> {
        let start = self.cur_span().start;
        self.bump(); // foreign
        self.skip_nls();
        let abi = match self.cur().clone() {
            Tok::StrLit(s) => { self.bump(); s }
            _ => { self.err("E0005", "expected an ABI string (e.g. \"C\") after `foreign`"); return None; }
        };
        self.skip_nls();
        if !matches!(self.cur(), Tok::LBrace) { self.err("E0005", "expected `{` after `foreign \"C\"`"); return None; }
        self.bump();
        let mut decls = Vec::new();
        loop {
            self.skip_nls();
            if matches!(self.cur(), Tok::RBrace) { self.bump(); break; }
            if matches!(self.cur(), Tok::Eof) { self.err("E0005", "unterminated `foreign` block"); return None; }
            if !matches!(self.cur(), Tok::Fun) { self.err("E0005", "expected `fun` in `foreign` block"); self.recover(); continue; }
            self.bump();
            let (name, name_span) = match self.expect_ident("foreign function name") { Some(x)=>x, None=>return None };
            self.expect(Tok::LParen, "expected `(` after foreign function name")?;
            let mut params = vec![];
            loop {
                self.skip_nls();
                if matches!(self.cur(), Tok::RParen) { self.bump(); break; }
                let (pn, ps) = match self.expect_ident("parameter name") { Some(x)=>x, None=>return None };
                self.expect(Tok::Colon, "expected `:` after parameter name")?;
                let ty = self.parse_type()?;
                params.push(Param { name: pn, span: ps, ty, mutable: false, unit: None });
                self.skip_nls();
                match self.cur() { Tok::Comma => { self.bump(); } Tok::RParen => {} _ => { self.err("E0005", "expected `,` or `)`"); return None; } }
            }
            let mut ret = Ty::Unit;
            let mut ret_span = Span::empty(self.cur_span().start);
            if matches!(self.cur(), Tok::Colon) { self.bump(); ret_span = self.cur_span(); ret = self.parse_type()?; }
            else if matches!(self.cur(), Tok::Arrow) {
                let sp = self.cur_span();
                self.err_at("E0005", sp, "the `->` return spelling was removed; use `): Ret`");
                self.bump(); ret_span = self.cur_span(); ret = self.parse_type()?;
            }
            self.skip_nls();
            let symbol = if matches!(self.cur(), Tok::Ident(k) if k == "symbol") {
                self.bump(); self.skip_nls();
                match self.cur().clone() { Tok::StrLit(x) => { self.bump(); Some(x) } _ => None }
            } else { None };
            self.skip_nls();
            let safety = if matches!(self.cur(), Tok::Ident(k) if k == "safety") {
                self.bump(); self.skip_nls();
                match self.cur().clone() { Tok::StrLit(x) => { self.bump(); Some(x) } _ => None }
            } else { None };
            self.skip_nls();
            self.expect_semi("foreign function")?;
            decls.push(ForeignDecl {
                id: self.fresh(), abi: abi.clone(), name, name_span, params, ret, ret_span,
                symbol, safety,
                span: Span::new(start, self.prev_span().end),
                module: String::new(), cfg: vec![],
            });
        }
        // Emit extras via `pending_items`.
        let mut it = decls.into_iter();
        let first = it.next()?;
        self.pending_items.extend(it.map(Item::ForeignDecl));
        Some(Item::ForeignDecl(first))
    }

    /// `global var NAME: T = init;` (with `Read<T>` or `Write<T>`).
    fn parse_global(&mut self, is_pub: bool) -> Option<GlobalDecl> {
        let start = self.cur_span().start;
        self.bump(); // global
        match self.cur() {
            Tok::Var => {}
            Tok::Ident(s) if s == "val" => {
                self.err(
                    "E0005",
                    "legacy `val` keyword was removed; use `global var NAME: Read<T> = ...` or `Write<T>`",
                );
                return None;
            }
            _ => {
                self.err("E0005", "expected `var` after `global`");
                return None;
            }
        }
        self.bump();
        let (name, name_span) = self.expect_ident("global name")?;
        self.expect(Tok::Colon, "expected `:` after global name")?;
        let ty = self.parse_type()?;
        let mut unit = None;
        if matches!(self.cur(), Tok::At) {
            self.bump();
            unit = Some(self.parse_unit_expr()?);
        }
        self.expect(Tok::Eq, "expected `=` before global initializer")?;
        let init = self.parse_expr()?;
        self.expect_semi("global declaration")?;
        let end = self.prev_span().end;
        Some(GlobalDecl {
            id: self.fresh(),
            name,
            name_span,
            ty,
            unit,
            init,
            span: Span::new(start, end),
            module: String::new(),
            is_pub,
            cfg: vec![],
        })
    }

    fn parse_fun(&mut self, is_pub: bool) -> Option<FunDecl> {
        let start = self.cur_span().start;
        self.bump(); // fun
        let (name, name_span) = self.expect_ident("function name")?;
        if matches!(self.cur(), Tok::Lt) {
            self.err(
                "E0800",
                "generic functions are not yet supported in Cremona 0.1.0",
            );
            return None;
        }
        self.expect(Tok::LParen, "expected `(` after function name")?;
        let mut params = vec![];
        loop {
            self.skip_nls();
            if matches!(self.cur(), Tok::RParen) {
                self.bump();
                break;
            }
            let (pn, ps) = self.expect_ident("parameter name")?;
            self.expect(Tok::Colon, "expected `:` after parameter name")?;
            let ty = self.parse_type()?;
            let mut unit = None;
            if matches!(self.cur(), Tok::At) {
                self.bump();
                unit = Some(self.parse_unit_expr()?);
            }
            params.push(Param {
                name: pn,
                span: ps,
                ty,
                mutable: false,
                unit,
            });
            match self.cur() {
                Tok::Comma => {
                    self.bump();
                }
                Tok::RParen => {}
                _ => {
                    self.err("E0005", "expected `,` or `)` in parameter list");
                    return None;
                }
            }
        }
        let mut ret = Ty::Unit;
        let mut ret_span = Span::empty(self.cur_span().start);
        let mut ret_unit = None;
        let mut has_ret = false;
        if matches!(self.cur(), Tok::Colon) {
            self.bump();
            has_ret = true;
        } else if matches!(self.cur(), Tok::Arrow) {
            let sp = self.cur_span();
            self.err_at("E0005", sp, "the `->` return spelling was removed; use `): Ret`");
            self.bump();
            has_ret = true;
        }
        if has_ret {
            ret_span = self.cur_span();
            ret = self.parse_type()?;
            if matches!(self.cur(), Tok::At) {
                self.bump();
                ret_unit = Some(self.parse_unit_expr()?);
            }
        }
        let mut noalloc = false;
        let mut noalloc_span = None;
        if self.at_ident("noalloc") {
            noalloc = true;
            noalloc_span = Some(self.cur_span());
            self.bump();
            self.skip_nls();
        }
        let body = self.parse_block()?;
        let end = body.span.end;
        Some(FunDecl {
            id: self.fresh(),
            name,
            name_span,
            params,
            ret,
            ret_span,
            ret_unit,
            body,
            span: Span::new(start, end),
            module: String::new(),
            is_pub,
            cfg: vec![],
            noalloc,
            noalloc_span,
        })
    }

    fn parse_region(&mut self) -> Option<RegionDecl> {
        let start = self.cur_span().start;
        self.bump(); // `region`
        self.skip_nls();
        let (name, name_span) = self.expect_ident("region name")?;
        let mut bytes = 1024 * 1024;
        if matches!(self.cur(), Tok::LParen) {
            self.bump();
            self.skip_nls();
            match self.cur().clone() {
                Tok::IntLit(v) if v > 0 && v <= 64 * 1024 * 1024 => {
                    bytes = v as usize;
                    self.bump();
                }
                _ => {
                    self.err("E0201", "expected positive byte size in `region Name(bytes)`");
                    return None;
                }
            }
            self.skip_nls();
            self.expect(Tok::RParen, "expected `)` after region size")?;
        }
        let end = self.prev_span().end;
        self.expect_semi("region declaration")?;
        Some(RegionDecl {
            id: self.fresh(),
            name,
            name_span,
            bytes,
            span: Span::new(start, end),
        })
    }

    fn parse_struct(&mut self, is_pub: bool) -> Option<StructDecl> {
        let start = self.cur_span().start;
        self.bump(); // struct
        let (name, name_span) = self.expect_ident("struct name")?;
        if matches!(self.cur(), Tok::Lt) {
            self.err(
                "E0800",
                "generic structs are not yet supported in Cremona 0.1.0",
            );
            return None;
        }
        let kind = match self.cur() {
            Tok::LBrace => {
                self.bump();
                let mut fields = vec![];
                loop {
                    self.skip_nls();
                    if matches!(self.cur(), Tok::RBrace) {
                        self.bump();
                        break;
                    }
                    if matches!(self.cur(), Tok::Pub) {
                        self.bump();
                    }
                    let (fn_, fs) = self.expect_ident("field name")?;
                    self.expect(Tok::Colon, "expected `:` after field name")?;
                    let ty = self.parse_type()?;
                    fields.push(StructField {
                        name: fn_,
                        span: fs,
                        ty,
                    });
                    self.skip_nls();
                    match self.cur() {
                        Tok::Comma => {
                            self.bump();
                        }
                        Tok::RBrace => {}
                        _ => {
                            self.err("E0005", "expected `,` or `}` in struct fields");
                            return None;
                        }
                    }
                }
                StructKind::Named(fields)
            }
            Tok::LParen => {
                self.bump();
                let mut tys = vec![];
                loop {
                    self.skip_nls();
                    if matches!(self.cur(), Tok::RParen) {
                        self.bump();
                        break;
                    }
                    tys.push(self.parse_type()?);
                    match self.cur() {
                        Tok::Comma => {
                            self.bump();
                        }
                        Tok::RParen => {}
                        _ => {
                            self.err("E0005", "expected `,` or `)` in tuple struct fields");
                            return None;
                        }
                    }
                }
                self.expect(Tok::Semi, "expected `;` after tuple struct")?;
                StructKind::Tuple(tys)
            }
            Tok::Semi => {
                self.bump();
                StructKind::Unit
            }
            _ => {
                self.err("E0005", "expected `{`, `(...)`, or `;` after struct name");
                return None;
            }
        };
        let end = self.prev_span().end;
        Some(StructDecl {
            id: self.fresh(),
            name,
            name_span,
            kind,
            span: Span::new(start, end),
            module: String::new(),
            is_pub,
            cfg: vec![],
        })
    }

    fn parse_enum(&mut self, is_pub: bool) -> Option<EnumDecl> {
        let start = self.cur_span().start;
        self.bump(); // enum
        let (name, name_span) = self.expect_ident("enum name")?;
        if matches!(self.cur(), Tok::Lt) {
            self.err(
                "E0800",
                "generic enums are not yet supported in Cremona 0.1.0",
            );
            return None;
        }
        self.expect(Tok::LBrace, "expected `{` after enum name")?;
        let mut variants = vec![];
        loop {
            self.skip_nls();
            if matches!(self.cur(), Tok::RBrace) {
                self.bump();
                break;
            }
            let (vn, vs) = self.expect_ident("variant name")?;
            let mut payload = vec![];
            if matches!(self.cur(), Tok::LParen) {
                self.bump();
                loop {
                    self.skip_nls();
                    if matches!(self.cur(), Tok::RParen) {
                        self.bump();
                        break;
                    }
                    payload.push(self.parse_type()?);
                    match self.cur() {
                        Tok::Comma => {
                            self.bump();
                        }
                        Tok::RParen => {}
                        _ => {
                            self.err("E0005", "expected `,` or `)` in variant payload");
                            return None;
                        }
                    }
                }
            } else if matches!(self.cur(), Tok::LBrace) {
                self.err(
                    "E0800",
                    "struct-variant syntax is not yet supported in Cremona 0.1.0",
                );
                return None;
            }
            variants.push(EnumVariant {
                name: vn,
                span: vs,
                payload,
            });
            self.skip_nls();
            match self.cur() {
                Tok::Comma => {
                    self.bump();
                }
                Tok::RBrace => {}
                _ => {
                    self.err("E0005", "expected `,` or `}` in enum variants");
                    return None;
                }
            }
        }
        let end = self.prev_span().end;
        Some(EnumDecl {
            id: self.fresh(),
            name,
            name_span,
            variants,
            span: Span::new(start, end),
            module: String::new(),
            is_pub,
            cfg: vec![],
        })
    }

    /// Units-of-measure expression after `@`: `*`/`/` left-assoc, postfix
    /// `^n` (optional `-`), identifiers and parentheses. Anything else is
    /// E0005; unknown unit *names* are E0401 in sema.
    fn parse_unit_expr(&mut self) -> Option<UnitExpr> {
        self.skip_nls();
        let mut e = self.parse_unit_atom()?;
        loop {
            match self.cur() {
                Tok::Star => {
                    self.bump();
                    self.skip_nls();
                    let rhs = self.parse_unit_atom()?;
                    e = UnitExpr::Mul(Box::new(e), Box::new(rhs));
                }
                Tok::Slash => {
                    self.bump();
                    self.skip_nls();
                    let rhs = self.parse_unit_atom()?;
                    e = UnitExpr::Div(Box::new(e), Box::new(rhs));
                }
                _ => break,
            }
        }
        Some(e)
    }

    fn parse_unit_atom(&mut self) -> Option<UnitExpr> {
        self.skip_nls();
        let mut e = match self.cur().clone() {
            Tok::Ident(n) => {
                let sp = self.cur_span();
                self.bump();
                UnitExpr::Name(n, sp)
            }
            Tok::LParen => {
                self.bump();
                let inner = self.parse_unit_expr()?;
                if !matches!(self.cur(), Tok::RParen) {
                    self.err("E0005", "expected `)` in unit expression");
                    return None;
                }
                self.bump();
                inner
            }
            _ => {
                self.err("E0005", "expected a unit name after `@`");
                return None;
            }
        };
        // Postfix `^n` power with optional `-` (`s^2`, `s^-1`).
        while matches!(self.cur(), Tok::Caret) {
            self.bump();
            let neg = if matches!(self.cur(), Tok::Minus) {
                self.bump();
                true
            } else {
                false
            };
            match self.cur().clone() {
                Tok::IntLit(n) => {
                    self.bump();
                    let mag = (n as i32).saturating_abs();
                    let exp = if neg { mag.saturating_neg() } else { mag };
                    e = UnitExpr::Pow(Box::new(e), exp);
                }
                _ => {
                    self.err("E0005", "expected an integer exponent after `^`");
                    return None;
                }
            }
        }
        Some(e)
    }

    /// Parse the integer rank in `Array<T, N>`.
    fn parse_array_rank(&mut self) -> Option<usize> {
        let rank = match self.cur().clone() {
            Tok::IntLit(v) if (1..=8).contains(&v) => v as usize,
            Tok::IntLit(v) => {
                self.err(
                    "E0201",
                    format!("array rank must be between 1 and 8, found {}", v),
                );
                // Recover with a valid rank so the type parser can finish;
                // front-end errors stop compilation before sema/codegen.
                1
            }
            other => {
                self.err(
                    "E0005",
                    format!("expected integer array rank, found {}", describe(&other)),
                );
                return None;
            }
        };
        self.bump();
        Some(rank)
    }

    fn parse_bounded_cap(&mut self, kind: &str) -> Option<usize> {
        let cap = match self.cur().clone() {
            Tok::IntLit(v) if (1..=65536).contains(&v) => v as usize,
            Tok::IntLit(v) => {
                self.err(
                    "E0201",
                    format!("`{}` capacity must be between 1 and 65536, found {}", kind, v),
                );
                1
            }
            other => {
                self.err(
                    "E0005",
                    format!("expected integer capacity for `{}`, found {}", kind, describe(&other)),
                );
                return None;
            }
        };
        self.bump();
        Some(cap)
    }

    /// Parse the `::method(args)` tail of an associated call after the base
    /// and any type arguments have already been consumed.
    fn parse_assoc_tail(
        &mut self,
        base: String,
        base_span: Span,
        type_args: Vec<Ty>,
        start: usize,
    ) -> Option<Expr> {
        if matches!(self.cur(), Tok::ColonColon | Tok::Dot) {
            self.bump();
        } else {
            self.err("E0005", "expected `.` or `::` after type arguments");
            return None;
        }
        let (method, mspan) = self.expect_ident("associated function name")?;
        self.expect(Tok::LParen, "expected `(` after associated function")?;
        let mut args = vec![];
        loop {
            self.skip_nls();
            if matches!(self.cur(), Tok::RParen) {
                self.bump();
                break;
            }
            args.push(self.parse_expr()?);
            self.skip_nls();
            match self.cur() {
                Tok::Comma => {
                    self.bump();
                }
                Tok::RParen => {}
                _ => {
                    self.err("E0005", "expected `,` or `)` in associated call");
                    return None;
                }
            }
        }
        let end = self.prev_span().end;
        Some(Expr {
            id: self.fresh(),
            span: Span::new(start, end),
            kind: ExprKind::AssocCall(Box::new(AssocCall {
                base,
                base_span,
                type_args,
                method,
                method_span: mspan,
                args,
            })),
        })
    }

    fn parse_type(&mut self) -> Option<Ty> {
        self.with_depth(|p| p.parse_type_inner())
    }

    fn parse_type_inner(&mut self) -> Option<Ty> {
        self.skip_nls();
        // Swift-style `borrow T` / `inout T` parameter & reference qualifiers.
        if matches!(self.cur(), Tok::Ident(k) if k == "borrow" || k == "inout") {
            let mutable = matches!(self.cur(), Tok::Ident(k) if k == "inout");
            self.bump();
            self.skip_nls();
            let inner = self.parse_type()?;
            return Some(Ty::Reference {
                lifetime: None,
                mutable,
                inner: Box::new(inner),
            });
        }
        // Secondary shorthand `*T` for raw pointers (`Pointer<T>` is primary).
        if matches!(self.cur(), Tok::Star) {
            self.bump();
            self.skip_nls();
            let inner = self.parse_type()?;
            return Some(Ty::Pointer {
                inner: Box::new(inner),
            });
        }
        // `&T`, `&mut T`, `&'a T`, `&'a mut T` (secondary shorthand; nesting rejected in sema).
        if matches!(self.cur(), Tok::Amp | Tok::AmpMut) {
            let mutable = matches!(self.cur(), Tok::AmpMut);
            self.bump();
            self.skip_nls();
            let lifetime = match self.cur().clone() {
                Tok::Lifetime(n) => {
                    self.bump();
                    self.skip_nls();
                    Some(n)
                }
                _ => None,
            };
            // `&mut` as two tokens (`&` `mut`) is also accepted.
            let mut mutable = mutable;
            if !mutable && matches!(self.cur(), Tok::Mut) {
                self.bump();
                self.skip_nls();
                mutable = true;
            }
            let inner = self.parse_type()?;
            return Some(Ty::Reference {
                lifetime,
                mutable,
                inner: Box::new(inner),
            });
        }
        match self.cur().clone() {
            Tok::Ident(n) => {
                let base = n.clone();
                let ty = match n.as_str() {
                    "Int32" => Ty::Int32,
                    "Int64" => Ty::Int64,
                    "Float64" => Ty::Float64,
                    "Bool" => Ty::Bool,
                    "String" => Ty::Str,
                    "Unit" => Ty::Unit,
                    // Nominal struct/enum types resolve in sema (unknown names are E0201 there).
                    _ => Ty::Named(n.clone()),
                };
                let sp = self.cur_span();
                self.bump();
                // `Array<T, N>` carries a compile-time rank, so the second
                // argument is an integer literal rather than a type.
                if n == "Array" && matches!(self.cur(), Tok::Lt) {
                    self.bump();
                    self.skip_nls();
                    let elem = self.parse_type()?;
                    self.skip_nls();
                    self.expect(Tok::Comma, "expected `,` between element type and rank")?;
                    self.skip_nls();
                    let rank = self.parse_array_rank()?;
                    self.skip_nls();
                    self.expect(Tok::Gt, "expected `>` after array rank")?;
                    return Some(Ty::Generic {
                        base: format!("Array{}", rank),
                        args: vec![elem],
                    });
                }
                if n == "Vec" && matches!(self.cur(), Tok::Lt) {
                    self.bump();
                    self.skip_nls();
                    let elem = self.parse_type()?;
                    self.skip_nls();
                    if matches!(self.cur(), Tok::Gt) {
                        self.bump();
                        return Some(Ty::Generic {
                            base: "Vec".to_string(),
                            args: vec![elem],
                        });
                    }
                    self.expect(Tok::Comma, "expected `,` or `>` in `Vec<...>`")?;
                    self.skip_nls();
                    let mut cap_opt: Option<usize> = None;
                    let mut region_opt: Option<String> = None;
                    if self.at_ident("Capacity") {
                        self.bump();
                        self.skip_nls();
                        self.expect(Tok::Lt, "expected `<` after `Capacity`")?;
                        self.skip_nls();
                        let cap = self.parse_bounded_cap("Capacity")?;
                        self.skip_nls();
                        self.expect(Tok::Gt, "expected `>` after `Capacity`")?;
                        cap_opt = Some(cap);
                        self.skip_nls();
                        if matches!(self.cur(), Tok::Comma) {
                            self.bump();
                            self.skip_nls();
                            let (rname, _) = self.expect_ident("allocation region name")?;
                            region_opt = Some(rname);
                        }
                    } else {
                        let (rname, _) = self.expect_ident("`Capacity<N>` or allocation region name")?;
                        region_opt = Some(rname);
                    }
                    self.skip_nls();
                    self.expect(Tok::Gt, "expected `>` after `Vec` storage parameters")?;
                    return Some(match (cap_opt, region_opt.as_deref()) {
                        (Some(cap), None | Some("Stack")) => Ty::Generic {
                            base: format!("BoundedVec{}", cap),
                            args: vec![elem],
                        },
                        (Some(cap), Some(region)) => Ty::Generic {
                            base: format!("BoundedRegionVec_{}_{}", cap, region),
                            args: vec![elem],
                        },
                        (None, Some("Heap")) => Ty::Generic {
                            base: "Vec".to_string(),
                            args: vec![elem],
                        },
                        (None, Some(region)) => Ty::Generic {
                            base: format!("ArenaVec_{}", region),
                            args: vec![elem],
                        },
                        (None, None) => unreachable!(),
                    });
                }
                if n == "BoundedVec" && matches!(self.cur(), Tok::Lt) {
                    self.bump();
                    self.skip_nls();
                    let elem = self.parse_type()?;
                    self.skip_nls();
                    self.expect(Tok::Comma, "expected `,` between element type and capacity")?;
                    self.skip_nls();
                    let cap = self.parse_bounded_cap("BoundedVec")?;
                    self.skip_nls();
                    self.expect(Tok::Gt, "expected `>` after BoundedVec capacity")?;
                    return Some(Ty::Generic {
                        base: format!("BoundedVec{}", cap),
                        args: vec![elem],
                    });
                }
                if n == "BoundedString" && matches!(self.cur(), Tok::Lt) {
                    self.bump();
                    self.skip_nls();
                    let cap = self.parse_bounded_cap("BoundedString")?;
                    self.skip_nls();
                    self.expect(Tok::Gt, "expected `>` after BoundedString capacity")?;
                    return Some(Ty::Generic {
                        base: format!("BoundedString{}", cap),
                        args: vec![],
                    });
                }
                // Generic application `Name<T, ...>` (only Option/Result/Vec
                // reach sema; anything else is rejected there).
                if matches!(self.cur(), Tok::Lt) {
                    self.bump();
                    self.skip_nls();
                    let mut ref_lt: Option<String> = None;
                    if (base == "Reference" || base == "MutableReference")
                        && matches!(self.cur(), Tok::Lifetime(_))
                    {
                        if let Tok::Lifetime(lt) = self.cur().clone() {
                            ref_lt = Some(lt);
                            self.bump();
                            self.skip_nls();
                            self.expect(Tok::Comma, "expected `,` after reference lifetime")?;
                            self.skip_nls();
                        }
                    }
                    let mut args = vec![];
                    loop {
                        self.skip_nls();
                        if matches!(self.cur(), Tok::Gt) {
                            self.bump();
                            break;
                        }
                        args.push(self.parse_type()?);
                        self.skip_nls();
                        match self.cur() {
                            Tok::Comma => {
                                self.bump();
                            }
                            Tok::Gt => {}
                            _ => {
                                self.err("E0005", "expected `,` or `>` in type arguments");
                                return None;
                            }
                        }
                    }
                    if base == "Pointer" {
                        if args.len() != 1 {
                            self.err("E0201", "`Pointer<T>` expects exactly 1 type argument");
                            return None;
                        }
                        return Some(Ty::Pointer {
                            inner: Box::new(args.remove(0)),
                        });
                    }
                    if base == "Reference" || base == "MutableReference" {
                        if args.len() != 1 {
                            self.err(
                                "E0201",
                                format!("`{}<T>` expects exactly 1 type argument", base),
                            );
                            return None;
                        }
                        return Some(Ty::Reference {
                            lifetime: ref_lt,
                            mutable: base == "MutableReference",
                            inner: Box::new(args.remove(0)),
                        });
                    }
                    let _ = sp;
                    return Some(Ty::Generic { base, args });
                }
                // Reject [T] / fun(..) types (still deferred).
                if matches!(self.cur(), Tok::LBracket) {
                    self.err(
                        "E0800",
                        "slice and array types are not yet supported in Cremona 0.1.0",
                    );
                    return None;
                }
                Some(ty)
            }
            Tok::LParen => {
                // `()` unit, or a function type `(A, B) -> R`.
                self.bump();
                self.skip_nls();
                if matches!(self.cur(), Tok::RParen) {
                    self.bump();
                    // `() -> R` is a zero-parameter function type.
                    if matches!(self.cur(), Tok::Arrow) {
                        self.bump();
                        self.skip_nls();
                        let ret = self.parse_type()?;
                        return Some(Ty::Fn { params: vec![], ret: Box::new(ret) });
                    }
                    return Some(Ty::Unit);
                }
                let mut params = vec![];
                loop {
                    self.skip_nls();
                    params.push(self.parse_type()?);
                    self.skip_nls();
                    if matches!(self.cur(), Tok::Comma) {
                        self.bump();
                        continue;
                    }
                    break;
                }
                if matches!(self.cur(), Tok::RParen) {
                    self.bump();
                } else {
                    self.err("E0005", "expected `)` in function type");
                    return None;
                }
                if matches!(self.cur(), Tok::Arrow) {
                    self.bump();
                    self.skip_nls();
                    let ret = self.parse_type()?;
                    return Some(Ty::Fn { params, ret: Box::new(ret) });
                }
                self.err("E0800", "tuple types are not yet supported in Cremona 0.1.0");
                None
            }
            _ => {
                self.err(
                    "E0005",
                    format!("expected type, found {}", describe(self.cur())),
                );
                None
            }
        }
    }

    // ---------- blocks / statements ----------

    /// `match (scrutinee) { pat [if guard] -> body, ... }`.
    /// Arm bodies are blocks (parsed) or single expressions (wrapped).
    fn parse_match(&mut self) -> Option<(Expr, Vec<MatchArm>)> {
        self.expect(Tok::LParen, "expected `(` after `match`")?;
        let scrutinee = self.parse_expr()?;
        self.skip_nls();
        self.expect(Tok::RParen, "expected `)` after `match` scrutinee")?;
        self.skip_nls();
        self.expect(Tok::LBrace, "expected `{` for `match` arms")?;
        let mut arms = vec![];
        loop {
            self.skip_nls();
            if matches!(self.cur(), Tok::RBrace) {
                self.bump();
                break;
            }
            if matches!(self.cur(), Tok::Eof) {
                self.err("E0005", "unclosed `match`: missing `}`");
                return None;
            }
            let asp = self.cur_span().start;
            let pat = self.parse_pat()?;
            let mut guard = None;
            if matches!(self.cur(), Tok::If) {
                self.bump();
                guard = Some(self.parse_expr()?);
            }
            self.expect(Tok::Arrow, "expected `->` after match pattern")?;
            self.skip_nls();
            let body = if matches!(self.cur(), Tok::LBrace) {
                self.parse_block()?
            } else {
                let e = self.parse_expr()?;
                let esp = e.span;
                Block {
                    id: self.fresh(),
                    stmts: vec![],
                    tail: Some(Box::new(e)),
                    span: esp,
                }
            };
            let end = body.span.end;
            arms.push(MatchArm {
                pat,
                guard,
                body,
                span: Span::new(asp, end),
            });
            self.skip_nls();
            // Arms separator: `,` preferred; newline before `}` or next arm works.
            if matches!(self.cur(), Tok::Comma) {
                self.bump();
            } else if matches!(self.cur(), Tok::RBrace) | matches!(self.cur(), Tok::Eof) {
                continue;
            } else {
                // Next arm on a fresh line without comma: peek an arm-start.
                // Anything else is a missing separator.
                match self.cur() {
                    Tok::RBrace | Tok::Eof => {}
                    _ => {
                        // Try to continue anyway if it looks like a pattern start;
                        // else report. Pattern starts: `_`, literal, ident.
                        match self.cur() {
                            Tok::Ident(_)
                            | Tok::IntLit(_)
                            | Tok::FloatLit(_)
                            | Tok::StrLit(_)
                            | Tok::CharLit(_)
                            | Tok::True
                            | Tok::False => {}
                            _ => {
                                self.err("E0004", "expected `,` between `match` arms");
                                return None;
                            }
                        }
                    }
                }
            }
        }
        Some((scrutinee, arms))
    }

    /// Swift-style `switch expr { case PAT [where guard]: body ... default: body }`.
    fn parse_switch(&mut self) -> Option<(Expr, Vec<MatchArm>)> {
        let scrutinee = self.parse_nostruct_expr()?;
        self.skip_nls();
        self.expect(Tok::LBrace, "expected `{` for `switch` cases")?;
        let mut arms = vec![];
        loop {
            self.skip_nls();
            if matches!(self.cur(), Tok::RBrace) {
                self.bump();
                break;
            }
            if matches!(self.cur(), Tok::Eof) {
                self.err("E0005", "unclosed `switch`: missing `}`");
                return None;
            }
            let asp = self.cur_span().start;
            let (pat, guard) = match self.cur() {
                Tok::Default => {
                    self.bump();
                    (Pat::Wild, None)
                }
                Tok::Case => {
                    self.bump();
                    let p = self.parse_pat()?;
                    let g = if matches!(self.cur(), Tok::Where | Tok::If) {
                        self.bump();
                        Some(self.parse_expr()?)
                    } else {
                        None
                    };
                    (p, g)
                }
                _ => {
                    self.err("E0005", "expected `case` or `default` inside `switch`");
                    return None;
                }
            };
            if matches!(self.cur(), Tok::Colon | Tok::Arrow) {
                self.bump();
            } else {
                self.err("E0005", "expected `:` after `case` pattern");
                return None;
            }
            self.skip_nls();
            let body = if matches!(self.cur(), Tok::LBrace) {
                self.parse_block()?
            } else {
                let e = self.parse_expr()?;
                let esp = e.span;
                Block {
                    id: self.fresh(),
                    stmts: vec![],
                    tail: Some(Box::new(e)),
                    span: esp,
                }
            };
            let end = body.span.end;
            arms.push(MatchArm {
                pat,
                guard,
                body,
                span: Span::new(asp, end),
            });
            self.skip_nls();
            if matches!(self.cur(), Tok::Comma) {
                self.bump();
            }
        }
        Some((scrutinee, arms))
    }

    /// Parse one pattern (no top-level `|`; `parse_match` handles arms).
    fn parse_pat(&mut self) -> Option<Pat> {
        self.with_depth(|p| p.parse_pat_inner())
    }

    fn parse_pat_inner(&mut self) -> Option<Pat> {
        self.skip_nls();
        let head = self.parse_pat_atom()?;
        // `a | b` alternatives.
        if matches!(self.cur(), Tok::BitOr) {
            let mut alts = vec![head];
            while matches!(self.cur(), Tok::BitOr) {
                self.bump();
                alts.push(self.parse_pat_atom()?);
            }
            return Some(Pat::Or(alts));
        }
        Some(head)
    }

    fn parse_pat_atom(&mut self) -> Option<Pat> {
        self.skip_nls();
        let sp = self.cur_span();
        match self.cur().clone() {
            Tok::Ident(name) if name == "_" => {
                self.bump();
                Some(Pat::Wild)
            }
            Tok::IntLit(v) => {
                self.bump();
                // Suffixes are value-neutral in patterns: accept, warn, ignore.
                if let Tok::IntSuffix(k) = self.cur().clone() {
                    let sspan = self.cur_span();
                    let kind = match k {
                        crate::token::NumSuffix::I32 => "i32",
                        crate::token::NumSuffix::I64 => "i64",
                        crate::token::NumSuffix::F64 => "f64",
                    };
                    self.warn_suffix(sspan, kind);
                    self.bump();
                }
                Some(Pat::LitInt(v))
            }
            Tok::FloatLit(v) => {
                self.bump();
                if let Tok::IntSuffix(k) = self.cur().clone() {
                    let sspan = self.cur_span();
                    let kind = match k {
                        crate::token::NumSuffix::I32 => "i32",
                        crate::token::NumSuffix::I64 => "i64",
                        crate::token::NumSuffix::F64 => "f64",
                    };
                    self.warn_suffix(sspan, kind);
                    self.bump();
                }
                Some(Pat::LitFloat(v))
            }
            Tok::StrLit(v) => {
                self.bump();
                Some(Pat::LitStr(v))
            }
            Tok::CharLit(_) => {
                self.err(
                    "E0800",
                    "character patterns are not yet supported in Cremona 0.1.0",
                );
                None
            }
            Tok::True => {
                self.bump();
                Some(Pat::LitBool(true))
            }
            Tok::False => {
                self.bump();
                Some(Pat::LitBool(false))
            }
            Tok::Ident(name) => {
                self.bump();
                // Constructors in patterns (`None`, `Some(..)`, ...) take
                // precedence over bindings, as in Rust/OCaml.
                if name == "None" || name == "Some" || name == "Ok" || name == "Err" {
                    let sub = if matches!(self.cur(), Tok::LParen) {
                        self.parse_pat_parens()?
                    } else {
                        vec![]
                    };
                    return Some(Pat::Variant {
                        ty: None,
                        variant: name,
                        span: sp,
                        sub,
                    });
                }
                // `Type::Variant(subs)` qualified form.
                if matches!(self.cur(), Tok::ColonColon) {
                    self.bump();
                    let (vname, _) = self.expect_ident("variant name")?;
                    // Unit variants take no parens; payload variants require them.
                    let sub = if matches!(self.cur(), Tok::LParen) {
                        self.parse_pat_parens()?
                    } else {
                        vec![]
                    };
                    return Some(Pat::Variant {
                        ty: Some(name),
                        variant: vname,
                        span: sp,
                        sub,
                    });
                }
                // `Name { f, g: p }` struct pattern.
                if matches!(self.cur(), Tok::LBrace) {
                    self.bump();
                    let mut fields = vec![];
                    loop {
                        self.skip_nls();
                        if matches!(self.cur(), Tok::RBrace) {
                            self.bump();
                            break;
                        }
                        let (fname, _) = self.expect_ident("field name")?;
                        let sub = if matches!(self.cur(), Tok::Colon) {
                            self.bump();
                            Some(self.parse_pat()?)
                        } else {
                            None
                        };
                        fields.push((fname, sub));
                        self.skip_nls();
                        match self.cur() {
                            Tok::Comma => {
                                self.bump();
                            }
                            Tok::RBrace => {}
                            _ => {
                                self.err("E0005", "expected `,` or `}` in struct pattern");
                                return None;
                            }
                        }
                    }
                    return Some(Pat::Struct { name, fields });
                }
                // `Variant(subs)` bare form or plain binding.
                if matches!(self.cur(), Tok::LParen) {
                    let sub = self.parse_pat_parens()?;
                    return Some(Pat::Variant {
                        ty: None,
                        variant: name,
                        span: sp,
                        sub,
                    });
                }
                Some(Pat::Bind(name, sp))
            }
            t => {
                self.err("E0005", format!("expected pattern, found {}", describe(&t)));
                None
            }
        }
    }

    /// Parenthesized expression (struct literals re-allowed inside).
    fn parse_paren_inner(&mut self, sp: Span) -> Option<Expr> {
        if matches!(self.cur(), Tok::RParen) {
            self.err(
                "E0800",
                "unit literal `()` is not yet supported in Cremona 0.1.0",
            );
            return None;
        }
        let e = self.parse_expr()?;
        self.skip_nls();
        self.expect(Tok::RParen, "expected `)`")?;
        Some(Expr {
            id: self.fresh(),
            span: Span::new(sp.start, self.prev_span().end),
            kind: e.kind,
        })
    }

    /// `(p0, p1)` sub-pattern list (also `()` for unit variants).
    fn parse_pat_parens(&mut self) -> Option<Vec<Pat>> {
        self.expect(Tok::LParen, "expected `(` for pattern arguments")?;
        let mut subs = vec![];
        loop {
            self.skip_nls();
            if matches!(self.cur(), Tok::RParen) {
                self.bump();
                break;
            }
            subs.push(self.parse_pat()?);
            self.skip_nls();
            match self.cur() {
                Tok::Comma => {
                    self.bump();
                }
                Tok::RParen => {}
                _ => {
                    self.err("E0005", "expected `,` or `)` in pattern arguments");
                    return None;
                }
            }
        }
        Some(subs)
    }

    fn parse_block(&mut self) -> Option<Block> {
        self.with_depth(|p| p.parse_block_inner())
    }

    fn parse_block_inner(&mut self) -> Option<Block> {
        self.skip_nls();
        let start = self.cur_span().start;
        self.expect(Tok::LBrace, "expected `{` to begin block")?;
        let id = self.fresh();
        let mut stmts = vec![];
        loop {
            self.skip_nls();
            if matches!(self.cur(), Tok::RBrace) {
                let end = self.cur_span().end;
                self.bump();
                return Some(Block {
                    id,
                    stmts,
                    tail: None,
                    span: Span::new(start, end),
                });
            }
            if matches!(self.cur(), Tok::Eof) {
                self.err("E0005", "unclosed block: missing `}`");
                return None;
            }
            // Tail expression? Try: if next tokens form `}` after an expression with no separator.
            // Strategy: parse statement; Stmt::Expr without trailing separator + `}` => convert to tail.
            let stmt_start = self.cur_span().start;
            match self.parse_stmt()? {
                ParsedStmt::Stmt(s) => {
                    stmts.push(s);
                    stmts.append(&mut self.pending);
                }
                ParsedStmt::Bare(e, espan) => {
                    // Postfix `if`/`unless` (A2): same-line only, as at
                    // top level (a newline surfaces as `Nl` first).
                    // Statement-level like Perl/Ruby modifiers, so tail
                    // position stays a statement (no missing-`else` error).
                    let post = self.parse_postfix_cond(espan)?;
                    if let Some(cond) = post {
                        let end = cond.span.end;
                        stmts.push(Stmt::If {
                            id: self.fresh(),
                            cond,
                            then_b: Box::new(Block {
                                id: self.fresh(),
                                stmts: vec![Stmt::Expr {
                                    id: self.fresh(),
                                    expr: e,
                                    span: espan,
                                }],
                                tail: None,
                                span: espan,
                            }),
                            else_b: None,
                            span: Span::new(espan.start, end),
                        });
                        self.skip_nls();
                        if matches!(self.cur(), Tok::Semi) {
                            self.bump();
                        }
                        continue;
                    }
                    self.skip_nls();
                    match self.cur() {
                        Tok::Semi => {
                            self.bump();
                            stmts.push(Stmt::Expr {
                                id: self.fresh(),
                                expr: e,
                                span: espan,
                            });
                        }
                        Tok::RBrace => {
                            let end = self.cur_span().end;
                            self.bump();
                            return Some(Block {
                                id,
                                stmts,
                                tail: Some(Box::new(e)),
                                span: Span::new(start, end),
                            });
                        }
                        Tok::Eof => {
                            self.err("E0005", "unclosed block: missing `}`");
                            return None;
                        }
                        _ => {
                            // newline-separated: NLs were skipped, so next stmt follows.
                            // Require that there WAS a separator: check raw text between espan.end and here.
                            stmts.push(Stmt::Expr {
                                id: self.fresh(),
                                expr: e,
                                span: espan,
                            });
                            let _ = stmt_start;
                        }
                    }
                }
            }
        }
    }

    /// Convert an assignment LHS expression into a place (`x`, `a.b.c`,
    /// `*r`, `**r`). Anything else is not assignable.
    fn as_place(e: Expr) -> Option<Place> {
        match e.kind {
            ExprKind::Var(name) => Some(Place::Var(name, e.span)),
            ExprKind::Field {
                base,
                field,
                field_span,
            } => {
                let inner = Self::as_place(*base)?;
                Some(Place::Field {
                    base: Box::new(inner),
                    field,
                    span: field_span,
                })
            }
            ExprKind::Unary {
                op: UnOp::Deref,
                expr,
            } => {
                let inner = Self::as_place(*expr)?;
                Some(Place::Deref {
                    inner: Box::new(inner),
                    span: e.span,
                })
            }
            ExprKind::Index { base, indices } => {
                let inner = Self::as_place(*base)?;
                Some(Place::Index {
                    base: Box::new(inner),
                    indices,
                    span: e.span,
                })
            }
            _ => None,
        }
    }

    /// Fold `"a$x b${y}"` interpolation (D1) into concatenations.
    /// `first` is the leading literal (possibly `""`); a lone literal with
    /// no `InterpBegin` after returns unchanged (today's shape exactly).
    /// `to_string` already covers scalars; other payloads keep its E0201.
    /// Format specifiers (`{x:...}`) are rejected (deferred).
    fn parse_interp_rest(&mut self, first: Expr, _sp: Span) -> Option<Expr> {
        if !matches!(self.cur(), Tok::InterpBegin) {
            return Some(first);
        }
        let mut acc = first;
        loop {
            self.bump();
            self.skip_nls();
            let e = self.parse_expr()?;
            if matches!(self.cur(), Tok::Colon) {
                self.err(
                    "E0005",
                    "format specifiers (`${x:...}`) are not yet supported",
                );
                return None;
            }
            self.skip_nls();
            if !matches!(self.cur(), Tok::InterpEnd) {
                self.err("E0005", "expected `}` to close interpolation");
                return None;
            }
            self.bump();
            let espan = e.span;
            let conv = Expr {
                id: self.fresh(),
                span: espan,
                kind: ExprKind::Call {
                    name: "to_string".to_string(),
                    args: vec![e],
                },
            };
            acc = self.binary(BinOp::Add, acc, conv);
            if let Tok::StrCont(s) = self.cur().clone() {
                let cspan = self.cur_span();
                self.bump();
                let lit = Expr {
                    id: self.fresh(),
                    span: cspan,
                    kind: ExprKind::Str(s),
                };
                acc = self.binary(BinOp::Add, acc, lit);
            }
            if !matches!(self.cur(), Tok::InterpBegin) {
                break;
            }
        }
        Some(acc)
    }

    /// Postfix `if`/`unless` condition (A2). Call immediately after a bare
    /// expression statement, before skipping newlines: a same-line
    /// `if`/`unless` is postfix (any newline surfaces as `Nl` first).
    /// Yields the (possibly negated) condition, or `None` when absent.
    fn parse_postfix_cond(&mut self, espan: Span) -> Option<Option<Expr>> {
        if !matches!(self.cur(), Tok::If | Tok::Unless) {
            return Some(None);
        }
        let negate = matches!(self.cur(), Tok::Unless);
        self.bump();
        let mut cond = self.parse_nostruct_expr()?;
        if negate {
            let end = cond.span.end;
            cond = Expr {
                id: self.fresh(),
                span: Span::new(espan.start, end),
                kind: ExprKind::Unary {
                    op: UnOp::Not,
                    expr: Box::new(cond),
                },
            };
        }
        Some(Some(cond))
    }

    fn parse_stmt(&mut self) -> Option<ParsedStmt> {
        self.with_depth(|p| p.parse_stmt_inner())
    }

    fn parse_stmt_inner(&mut self) -> Option<ParsedStmt> {
        self.skip_nls();
        match self.cur().clone() {
            Tok::Guard => {
                // Swift-style `guard let PAT = expr else { ... }` or `guard cond else { ... }`.
                let start = self.cur_span().start;
                self.bump();
                if matches!(self.cur(), Tok::Let) {
                    self.bump();
                    let pat = self.parse_pat()?;
                    self.expect(Tok::Eq, "expected `=` after `guard let` pattern")?;
                    let scrutinee = self.parse_nostruct_expr()?;
                    self.skip_nls();
                    self.expect(Tok::Else, "expected `else` in `guard let`")?;
                    let else_b = Box::new(self.parse_block()?);
                    let end = else_b.span.end;
                    self.expect_separator_opt();
                    return Some(ParsedStmt::Stmt(Stmt::LetElse {
                        id: self.fresh(),
                        scrutinee: Box::new(scrutinee),
                        pat,
                        else_b,
                        span: Span::new(start, end),
                    }));
                }
                let cond = self.parse_nostruct_expr()?;
                self.skip_nls();
                self.expect(Tok::Else, "expected `else` in `guard`")?;
                let else_b = Box::new(self.parse_block()?);
                let end = else_b.span.end;
                self.expect_separator_opt();
                let neg_cond = Expr {
                    id: self.fresh(),
                    span: cond.span,
                    kind: ExprKind::Unary {
                        op: UnOp::Not,
                        expr: Box::new(cond),
                    },
                };
                Some(ParsedStmt::Stmt(Stmt::If {
                    id: self.fresh(),
                    cond: neg_cond,
                    then_b: else_b,
                    else_b: None,
                    span: Span::new(start, end),
                }))
            }
            Tok::Let => {
                // `let PAT = expr else DIVERGING` (B3): bindings join the
                // current scope; divergence is enforced in sema via `Flow`.
                let start = self.cur_span().start;
                self.bump();
                let pat = self.parse_pat()?;
                self.expect(Tok::Eq, "expected `=` after `let` pattern")?;
                let scrutinee = self.parse_nostruct_expr()?;
                let save = self.pos;
                self.skip_nls();
                if !matches!(self.cur(), Tok::Else) {
                    self.pos = save;
                    self.err("E0005", "`let` needs a diverging `else` block");
                    return None;
                }
                self.bump();
                let else_b = Box::new(self.parse_block()?);
                let end = else_b.span.end;
                self.expect_separator_opt();
                Some(ParsedStmt::Stmt(Stmt::LetElse {
                    id: self.fresh(),
                    scrutinee: Box::new(scrutinee),
                    pat,
                    else_b,
                    span: Span::new(start, end),
                }))
            }
            Tok::Ident(s)
                if s == "val"
                    && matches!(
                        self.toks.get(self.pos + 1).map(|t| &t.kind),
                        Some(Tok::Ident(_))
                    ) =>
            {
                self.err(
                    "E0005",
                    "legacy `val` keyword was removed; use `var` (defaults to `Read<T>`) or `var x: Write<T> = ...`",
                );
                while !matches!(
                    self.cur(),
                    Tok::Semi | Tok::Nl | Tok::RBrace | Tok::Eof
                ) {
                    self.bump();
                }
                None
            }
            Tok::Var => {
                let start = self.cur_span().start;
                self.bump();
                let (name, nspan) = self.expect_ident("variable name")?;
                // Struct destructuring: `var Point { x, y } = e`
                // desugars to a hygienic temp plus one field read per name,
                // so every later stage sees only ordinary statements.
                if matches!(self.cur(), Tok::LBrace) {
                    self.bump();
                    self.skip_nls();
                    let mut fields: Vec<(String, Span)> = vec![];
                    loop {
                        if matches!(self.cur(), Tok::RBrace) {
                            break;
                        }
                        let (f, fs) = self.expect_ident("field name")?;
                        fields.push((f, fs));
                        self.skip_nls();
                        if matches!(self.cur(), Tok::Comma) {
                            self.bump();
                            self.skip_nls();
                        } else {
                            break;
                        }
                    }
                    if fields.is_empty() {
                        self.err("E0005", "destructure needs at least one field");
                        return None;
                    }
                    self.expect(Tok::RBrace, "expected `}` after destructured fields")?;
                    let mut dperm_write = false;
                    if matches!(self.cur(), Tok::Colon) {
                        self.bump();
                        let ann = self.parse_type()?;
                        if let Ty::Generic { base, .. } = &ann {
                            if base == "Write" {
                                dperm_write = true;
                            }
                        }
                    }
                    self.expect(Tok::Eq, "expected `=` in destructuring declaration")?;
                    let init = self.parse_expr()?;
                    let end = init.span.end;
                    self.expect_separator("destructuring declaration")?;
                    let span = Span::new(start, end);
                    let tname = self.tmp_name();
                    let tspan = init.span;
                    // The leading struct name annotates the temp, so a
                    // wrong name fails through the ordinary annotation check.
                    let sty = Some(Ty::Named(name));
                    let mut out = vec![Stmt::Var {
                        id: self.fresh(),
                        name: tname.clone(),
                        name_span: tspan,
                        ty: sty,
                        unit: None,
                        init,
                        synthetic: true,
                        synthetic_writable: false,
                        span,
                    }];
                    for (f, fs) in fields {
                        let base = Expr {
                            id: self.fresh(),
                            span: tspan,
                            kind: ExprKind::Var(tname.clone()),
                        };
                        let read = Expr {
                            id: self.fresh(),
                            span: fs,
                            kind: ExprKind::Field {
                                base: Box::new(base),
                                field: f.clone(),
                                field_span: fs,
                            },
                        };
                        out.push(Stmt::Var {
                            id: self.fresh(),
                            name: f,
                            name_span: fs,
                            ty: None,
                            unit: None,
                            init: read,
                            synthetic: true,
                            synthetic_writable: dperm_write,
                            span: fs,
                        });
                    }
                    let mut it = out.drain(..);
                    let first = it.next()?;
                    self.pending.extend(it);
                    return Some(ParsedStmt::Stmt(first));
                }
                let mut ty = None;
                if matches!(self.cur(), Tok::Colon) {
                    self.bump();
                    ty = Some(self.parse_type()?);
                }
                // Optional `@unit` annotation (units of measure).
                let mut unit = None;
                if matches!(self.cur(), Tok::At) {
                    self.bump();
                    unit = Some(self.parse_unit_expr()?);
                }
                self.expect(Tok::Eq, "expected `=` in variable declaration")?;
                let init = self.parse_expr()?;
                let end = init.span.end;
                self.expect_separator("variable declaration")?;
                let span = Span::new(start, end);
                Some(ParsedStmt::Stmt(Stmt::Var {
                    id: self.fresh(),
                    name,
                    name_span: nspan,
                    ty,
                    unit,
                    init,
                    synthetic: false,
                    synthetic_writable: false,
                    span,
                }))
            }
            Tok::If | Tok::Unless => {
                let start = self.cur_span().start;
                let negate = matches!(self.cur(), Tok::Unless);
                self.bump();
                // `if let PAT = expr { } [else { }]` desugars to match with a
                // wildcard fallback (always exhaustive).
                if matches!(self.cur(), Tok::Let) {
                    if negate {
                        self.err("E0005", "`unless let` is not supported; use `if let`");
                        return None;
                    }
                    self.bump();
                    // Chain levels (B2): the first is always
                    // `let PAT = expr`; further `&&`-joined levels are
                    // `let` patterns or boolean conditions, nested per
                    // the RFC 2497 desugar. Scrutinees parse below `&&`
                    // so chains bind; `||`/`|>` need parentheses now.
                    let pat0 = self.parse_pat()?;
                    self.expect(Tok::Eq, "expected `=` after `if let` pattern")?;
                    self.no_struct += 1;
                    let scr0 = self.parse_cmp()?;
                    self.no_struct -= 1;
                    let mut levels: Vec<(Option<Pat>, Expr)> = vec![(Some(pat0), scr0)];
                    loop {
                        if !matches!(self.peek_next(), Tok::AndAnd | Tok::And) {
                            break;
                        }
                        self.skip_nls();
                        self.bump();
                        self.skip_nls();
                        if matches!(self.cur(), Tok::Let) {
                            self.bump();
                            let p = self.parse_pat()?;
                            self.expect(Tok::Eq, "expected `=` after `if let` pattern")?;
                            self.no_struct += 1;
                            let s = self.parse_cmp()?;
                            self.no_struct -= 1;
                            levels.push((Some(p), s));
                        } else {
                            self.no_struct += 1;
                            let c = self.parse_cmp()?;
                            self.no_struct -= 1;
                            levels.push((None, c));
                        }
                    }
                    if matches!(self.peek_next(), Tok::OrOr | Tok::Or | Tok::Pipe) {
                        self.err(
                            "E0005",
                            "`||` and `|>` need parentheses inside an `if let` chain",
                        );
                        return None;
                    }
                    let then_b = Box::new(self.parse_block()?);
                    let else_b = {
                        let save = self.pos;
                        self.skip_nls();
                        if matches!(self.cur(), Tok::Else) {
                            self.bump();
                            Some(Box::new(self.parse_block()?))
                        } else {
                            self.pos = save;
                            None
                        }
                    };
                    let end = else_b
                        .as_ref()
                        .map(|b| b.span.end)
                        .unwrap_or(then_b.span.end);
                    let span = Span::new(start, end);
                    let fallback = match else_b {
                        Some(b) => b,
                        None => Box::new(Block {
                            id: self.fresh(),
                            stmts: vec![],
                            tail: None,
                            span: Span::new(end, end),
                        }),
                    };
                    let wild = MatchArm {
                        pat: Pat::Wild,
                        guard: None,
                        body: (*fallback).clone(),
                        span: Span::new(end, end),
                    };
                    // Nest chain levels inside out; every failure arm runs
                    // a clone of the final fallback (B2).
                    let (first_pat, first_scr) = levels.remove(0);
                    let first_pat = first_pat.expect("first chain level is always `let`");
                    let mut body = *then_b;
                    for (pat_opt, scr) in levels.drain(..).rev() {
                        let inner_span = Span::new(scr.span.start, end);
                        let fail = MatchArm {
                            pat: Pat::Wild,
                            guard: None,
                            body: (*fallback).clone(),
                            span: Span::new(end, end),
                        };
                        let wrapped = match pat_opt {
                            Some(p) => Stmt::Match {
                                id: self.fresh(),
                                scrutinee: scr,
                                arms: vec![
                                    MatchArm {
                                        pat: p,
                                        guard: None,
                                        body,
                                        span: inner_span,
                                    },
                                    fail,
                                ],
                                span: inner_span,
                            },
                            None => Stmt::If {
                                id: self.fresh(),
                                cond: scr,
                                then_b: Box::new(body),
                                else_b: Some(fallback.clone()),
                                span: inner_span,
                            },
                        };
                        body = Block {
                            id: self.fresh(),
                            stmts: vec![wrapped],
                            tail: None,
                            span: inner_span,
                        };
                    }
                    let main = MatchArm {
                        pat: first_pat,
                        guard: None,
                        body,
                        span,
                    };
                    // Statement position: a statement match (Unit arms, no
                    // result temp) - not a discarded value match.
                    self.expect_separator_opt();
                    return Some(ParsedStmt::Stmt(Stmt::Match {
                        id: self.fresh(),
                        scrutinee: first_scr,
                        arms: vec![main, wild],
                        span,
                    }));
                }
                let mut cond = self.parse_nostruct_expr()?;
                if negate {
                    let end = cond.span.end;
                    cond = Expr {
                        id: self.fresh(),
                        span: Span::new(start, end),
                        kind: ExprKind::Unary {
                            op: UnOp::Not,
                            expr: Box::new(cond),
                        },
                    };
                }
                let then_b = Box::new(self.parse_block()?);
                let mut else_b = None;
                // `else` may be on next line: skip NLs already handled by parse_block? check:
                let save = self.pos;
                self.skip_nls();
                if matches!(self.cur(), Tok::Else) {
                    self.bump();
                    if matches!(self.cur(), Tok::If) {
                        // else-if: wrap in block
                        let estip = self.parse_stmt_if_rest()?;
                        let espan = estip.span;
                        else_b = Some(Box::new(Block {
                            id: self.fresh(),
                            stmts: vec![],
                            tail: Some(Box::new(estip)),
                            span: espan,
                        }));
                    } else {
                        else_b = Some(Box::new(self.parse_block()?));
                    }
                } else {
                    self.pos = save; // NLs belong to separator logic; harmless either way
                }
                let end = else_b
                    .as_ref()
                    .map(|b| b.span.end)
                    .unwrap_or(then_b.span.end);
                let span = Span::new(start, end);
                // Trailing `if`/`else` before `}`/EOF is a tail *value* (D5 tail rule),
                // not a Unit statement - but only when `else` is present (a bare `if`
                // without `else` stays a statement so Unit functions keep working).
                if else_b.is_some() {
                    let mut p = self.pos;
                    while matches!(self.toks.get(p).map(|t| &t.kind), Some(Tok::Nl)) {
                        p += 1;
                    }
                    if matches!(self.toks.get(p).map(|t| &t.kind), Some(Tok::Semi)) {
                        p += 1;
                        while matches!(self.toks.get(p).map(|t| &t.kind), Some(Tok::Nl)) {
                            p += 1;
                        }
                    }
                    let follows_close =
                        matches!(self.toks.get(p).map(|t| &t.kind), Some(Tok::RBrace) | None);
                    if follows_close {
                        return Some(ParsedStmt::Bare(
                            Expr {
                                id: self.fresh(),
                                span,
                                kind: ExprKind::If {
                                    cond: Box::new(cond),
                                    then_b,
                                    else_b,
                                },
                            },
                            span,
                        ));
                    }
                }
                self.expect_separator_opt();
                Some(ParsedStmt::Stmt(Stmt::If {
                    id: self.fresh(),
                    cond,
                    then_b,
                    else_b,
                    span,
                }))
            }
            Tok::Match | Tok::Switch => {
                let is_switch = matches!(self.cur(), Tok::Switch);
                let start = self.cur_span().start;
                self.bump();
                let (scrutinee, arms) = if is_switch {
                    self.parse_switch()?
                } else {
                    self.parse_match()?
                };
                let end = self.prev_span().end;
                let span = Span::new(start, end);
                // Tail-position match is a value (D5 tail rule).
                let mut q = self.pos;
                while matches!(self.toks.get(q).map(|t| &t.kind), Some(Tok::Nl)) {
                    q += 1;
                }
                if matches!(self.toks.get(q).map(|t| &t.kind), Some(Tok::Semi)) {
                    q += 1;
                    while matches!(self.toks.get(q).map(|t| &t.kind), Some(Tok::Nl)) {
                        q += 1;
                    }
                }
                let follows_close =
                    matches!(self.toks.get(q).map(|t| &t.kind), Some(Tok::RBrace) | None);
                if follows_close {
                    return Some(ParsedStmt::Bare(
                        Expr {
                            id: self.fresh(),
                            span,
                            kind: ExprKind::Match {
                                scrutinee: Box::new(scrutinee),
                                arms,
                            },
                        },
                        span,
                    ));
                }
                self.expect_separator_opt();
                Some(ParsedStmt::Stmt(Stmt::Match {
                    id: self.fresh(),
                    scrutinee,
                    arms,
                    span,
                }))
            }
            Tok::While | Tok::Until => {
                let start = self.cur_span().start;
                let negate = matches!(self.cur(), Tok::Until);
                self.bump();
                // `while let PAT = expr { }` (B1) desugars to
                // `loop { match expr { PAT => body, _ => break } }`.
                if matches!(self.cur(), Tok::Let) {
                    if negate {
                        self.err("E0005", "`until let` is not supported; use `while let`");
                        return None;
                    }
                    self.bump();
                    let pat = self.parse_pat()?;
                    self.expect(Tok::Eq, "expected `=` after `while let` pattern")?;
                    let scrutinee = self.parse_nostruct_expr()?;
                    let body = Box::new(self.parse_block()?);
                    let end = body.span.end;
                    let break_span = Span::new(end, end);
                    let wild = MatchArm {
                        pat: Pat::Wild,
                        guard: None,
                        body: Block {
                            id: self.fresh(),
                            stmts: vec![Stmt::Break {
                                id: self.fresh(),
                                value: None,
                                span: break_span,
                            }],
                            tail: None,
                            span: break_span,
                        },
                        span: break_span,
                    };
                    let main = MatchArm {
                        pat,
                        guard: None,
                        body: *body,
                        span: Span::new(start, end),
                    };
                    let match_span = Span::new(start, end);
                    let loop_body = Block {
                        id: self.fresh(),
                        stmts: vec![Stmt::Match {
                            id: self.fresh(),
                            scrutinee,
                            arms: vec![main, wild],
                            span: match_span,
                        }],
                        tail: None,
                        span: match_span,
                    };
                    self.expect_separator_opt();
                    return Some(ParsedStmt::Stmt(Stmt::Loop {
                        id: self.fresh(),
                        body: Box::new(loop_body),
                        span: Span::new(start, end),
                    }));
                }
                let mut cond = self.parse_nostruct_expr()?;
                if negate {
                    let end = cond.span.end;
                    cond = Expr {
                        id: self.fresh(),
                        span: Span::new(start, end),
                        kind: ExprKind::Unary {
                            op: UnOp::Not,
                            expr: Box::new(cond),
                        },
                    };
                }
                let body = Box::new(self.parse_block()?);
                let end = body.span.end;
                self.expect_separator_opt();
                Some(ParsedStmt::Stmt(Stmt::While {
                    id: self.fresh(),
                    cond,
                    body,
                    span: Span::new(start, end),
                }))
            }
            Tok::For => {
                let start = self.cur_span().start;
                self.bump();
                let has_paren = if matches!(self.cur(), Tok::LParen) {
                    self.bump();
                    self.skip_nls();
                    true
                } else {
                    false
                };
                let (var, var_span) = self.expect_ident("loop variable")?;
                match self.cur() {
                    Tok::In => self.bump(),
                    _ => {
                        self.err("E0005", "expected `in` after loop variable");
                        return None;
                    }
                }
                let head = self.parse_nostruct_expr()?;
                let iter = match self.cur() {
                    Tok::DotDot | Tok::DotDotEq => {
                        let inclusive = matches!(self.cur(), Tok::DotDotEq);
                        self.bump();
                        let hi = self.parse_nostruct_expr()?;
                        ForIter::Range {
                            lo: head,
                            hi,
                            inclusive,
                        }
                    }
                    // No `..`: iterate a `Vec` value (sema validates).
                    _ => ForIter::Each { vec: head },
                };
                if has_paren {
                    self.skip_nls();
                    self.expect(Tok::RParen, "expected `)` after `for` header")?;
                }
                let body = Box::new(self.parse_block()?);
                let end = body.span.end;
                self.expect_separator_opt();
                Some(ParsedStmt::Stmt(Stmt::For {
                    id: self.fresh(),
                    var,
                    var_span,
                    iter,
                    body,
                    span: Span::new(start, end),
                }))
            }
            Tok::Loop => {
                let start = self.cur_span().start;
                self.bump();
                let body = Box::new(self.parse_block()?);
                let end = body.span.end;
                let span = Span::new(start, end);
                // Trailing `loop` before `}`/EOF is a tail *value* (may carry
                // `break v`), mirroring the `if`/`else` tail rule.
                let mut p = self.pos;
                while matches!(self.toks.get(p).map(|t| &t.kind), Some(Tok::Nl)) {
                    p += 1;
                }
                if matches!(self.toks.get(p).map(|t| &t.kind), Some(Tok::Semi)) {
                    p += 1;
                    while matches!(self.toks.get(p).map(|t| &t.kind), Some(Tok::Nl)) {
                        p += 1;
                    }
                }
                let follows_close =
                    matches!(self.toks.get(p).map(|t| &t.kind), Some(Tok::RBrace) | None);
                if follows_close {
                    return Some(ParsedStmt::Bare(
                        Expr {
                            id: self.fresh(),
                            span,
                            kind: ExprKind::Loop { body },
                        },
                        span,
                    ));
                }
                self.expect_separator_opt();
                Some(ParsedStmt::Stmt(Stmt::Loop {
                    id: self.fresh(),
                    body,
                    span,
                }))
            }
            Tok::Break => {
                let start = self.cur_span().start;
                self.bump();
                self.skip_nls();
                let value = match self.cur() {
                    Tok::Semi | Tok::RBrace | Tok::Eof | Tok::Nl => None,
                    _ => Some(self.parse_expr()?),
                };
                self.expect_separator("break statement")?;
                let end = value.as_ref().map(|e| e.span.end).unwrap_or(start + 5);
                Some(ParsedStmt::Stmt(Stmt::Break {
                    id: self.fresh(),
                    value,
                    span: Span::new(start, end),
                }))
            }
            Tok::Continue => {
                let start = self.cur_span().start;
                self.bump();
                self.expect_separator("continue statement")?;
                Some(ParsedStmt::Stmt(Stmt::Continue {
                    id: self.fresh(),
                    span: Span::new(start, start + 8),
                }))
            }
            Tok::Return => {
                let start = self.cur_span().start;
                self.bump();
                // `return` with value unless separator/`}` follows
                self.skip_nls();
                let value = match self.cur() {
                    Tok::Semi | Tok::RBrace | Tok::Eof => None,
                    _ => Some(self.parse_expr()?),
                };
                self.expect_separator("return statement")?;
                let end = value.as_ref().map(|e| e.span.end).unwrap_or(start + 6);
                Some(ParsedStmt::Stmt(Stmt::Return {
                    id: self.fresh(),
                    value,
                    span: Span::new(start, end),
                }))
            }
            Tok::Semi => {
                self.bump();
                self.parse_stmt()
            }
            _ => {
                // bare expression (maybe assignment)
                let e = self.parse_expr()?;
                let espan = e.span;
                // Multiple assignment (C3): `a, b = e1, e2` evaluates all
                // right sides first (simultaneous, Lua-style), then assigns
                // left to right through hygienic temporaries.
                if matches!(self.cur(), Tok::Comma) {
                    let start = espan.start;
                    let mut lhss = vec![e];
                    while matches!(self.cur(), Tok::Comma) {
                        self.bump();
                        self.skip_nls();
                        lhss.push(self.parse_expr()?);
                    }
                    if !matches!(self.cur(), Tok::Eq) {
                        self.err(
                            "E0005",
                            "multiple assignment needs plain `=` (one `=` for the whole list)",
                        );
                        return None;
                    }
                    self.bump();
                    self.skip_nls();
                    let mut rhss = vec![self.parse_expr()?];
                    loop {
                        if !matches!(self.cur(), Tok::Comma) {
                            break;
                        }
                        self.bump();
                        self.skip_nls();
                        rhss.push(self.parse_expr()?);
                    }
                    if lhss.len() != rhss.len() {
                        self.err(
                            "E0005",
                            format!(
                                "multiple assignment needs equal counts ({} targets, {} values)",
                                lhss.len(),
                                rhss.len()
                            ),
                        );
                        return None;
                    }
                    let end = self.prev_span().end;
                    let mut stmts: Vec<Stmt> = vec![];
                    let mut tmps: Vec<Expr> = vec![];
                    for r in rhss.drain(..) {
                        let rspan = r.span;
                        let tname = self.tmp_name();
                        stmts.push(Stmt::Var {
                            id: self.fresh(),
                            name: tname.clone(),
                            name_span: rspan,
                            ty: None,
                            unit: None,
                            init: r,
                            synthetic: true,
                            synthetic_writable: false,
                            span: rspan,
                        });
                        tmps.push(Expr {
                            id: self.fresh(),
                            span: rspan,
                            kind: ExprKind::Var(tname),
                        });
                    }
                    for (l, t) in lhss.drain(..).zip(tmps.drain(..)) {
                        match Self::as_place(l) {
                            Some(target) => {
                                let aspan = t.span;
                                stmts.push(Stmt::Expr {
                                    id: self.fresh(),
                                    expr: Expr {
                                        id: self.fresh(),
                                        span: Span::new(aspan.start, aspan.end),
                                        kind: ExprKind::Assign {
                                            target,
                                            op: AssignOp::Set,
                                            value: Box::new(t),
                                        },
                                    },
                                    span: aspan,
                                });
                            }
                            None => {
                                self.err_at(
                                    "E0005",
                                    espan,
                                    "assignment target must be a variable, field path, or dereference",
                                );
                                return None;
                            }
                        }
                    }
                    self.expect_separator("assignment")?;
                    let block = Expr {
                        id: self.fresh(),
                        span: Span::new(start, end),
                        kind: ExprKind::Block(Block {
                            id: self.fresh(),
                            stmts,
                            tail: None,
                            span: Span::new(start, end),
                        }),
                    };
                    return Some(ParsedStmt::Stmt(Stmt::Expr {
                        id: self.fresh(),
                        expr: block,
                        span: Span::new(start, end),
                    }));
                }
                // assignment?
                match self.cur() {
                    Tok::Eq
                    | Tok::PlusEq
                    | Tok::MinusEq
                    | Tok::StarEq
                    | Tok::SlashEq
                    | Tok::PercentEq => {
                        let op = match self.cur() {
                            Tok::Eq => AssignOp::Set,
                            Tok::PlusEq => AssignOp::Add,
                            Tok::MinusEq => AssignOp::Sub,
                            Tok::StarEq => AssignOp::Mul,
                            Tok::SlashEq => AssignOp::Div,
                            _ => AssignOp::Rem,
                        };
                        let aspan = self.cur_span();
                        self.bump();
                        let value = self.parse_expr()?;
                        let end = value.span.end;
                        self.expect_separator("assignment")?;
                        match Self::as_place(e) {
                            Some(target) => {
                                let ae = Expr {
                                    id: self.fresh(),
                                    span: Span::new(espan.start, end),
                                    kind: ExprKind::Assign {
                                        target,
                                        op,
                                        value: Box::new(value),
                                    },
                                };
                                let _ = aspan;
                                // assignments are statements; wrap as Expr stmt w/ separator consumed
                                Some(ParsedStmt::Stmt(Stmt::Expr {
                                    id: self.fresh(),
                                    expr: ae,
                                    span: Span::new(espan.start, end),
                                }))
                            }
                            None => {
                                self.err_at("E0005", espan, "assignment target must be a variable, field path, or dereference");
                                None
                            }
                        }
                    }
                    _ => Some(ParsedStmt::Bare(e, espan)),
                }
            }
        }
    }

    fn parse_stmt_if_rest(&mut self) -> Option<Expr> {
        // after `else` when next is `if`: parse if-expression
        debug_assert!(matches!(self.cur(), Tok::If));
        self.bump();
        let start_span = self.cur_span();
        let cond = self.parse_nostruct_expr()?;
        let then_b = Box::new(self.parse_block()?);
        let mut else_b = None;
        let save = self.pos;
        self.skip_nls();
        if matches!(self.cur(), Tok::Else) {
            self.bump();
            if matches!(self.cur(), Tok::If) {
                let e = self.parse_stmt_if_rest()?;
                let sp = e.span;
                else_b = Some(Box::new(Block {
                    id: self.fresh(),
                    stmts: vec![],
                    tail: Some(Box::new(e)),
                    span: sp,
                }));
            } else {
                else_b = Some(Box::new(self.parse_block()?));
            }
        } else {
            self.pos = save;
        }
        let end = else_b
            .as_ref()
            .map(|b| b.span.end)
            .unwrap_or(then_b.span.end);
        Some(Expr {
            id: self.fresh(),
            span: Span::new(start_span.start, end),
            kind: ExprKind::If {
                cond: Box::new(cond),
                then_b,
                else_b,
            },
        })
    }

    // ---------- expressions (precedence climbing) ----------

    fn parse_expr(&mut self) -> Option<Expr> {
        self.with_depth(|p| p.parse_pipe())
    }

    /// D1 pipe (loosest precedence, left-associative): `x |> f(args)`
    /// lowers to `f(x, args)`; bare `x |> f` lowers to `f(x)`. Pure sugar:
    /// the desugared call typechecks like a written call (so arity and
    /// ownership errors point at the call, never at `|>` itself).
    fn parse_pipe(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_or()?;
        loop {
            if !matches!(self.peek_next(), Tok::Pipe) {
                break;
            }
            self.skip_nls();
            self.bump();
            self.skip_nls();
            let (name, _nspan) = self.expect_ident("function name after `|>`")?;
            let start = lhs.span.start;
            let mut args = vec![lhs];
            if matches!(self.cur(), Tok::LParen) {
                self.bump();
                loop {
                    self.skip_nls();
                    if matches!(self.cur(), Tok::RParen) {
                        self.bump();
                        break;
                    }
                    args.push(self.parse_expr()?);
                    self.skip_nls();
                    match self.cur() {
                        Tok::Comma => {
                            self.bump();
                        }
                        Tok::RParen => {}
                        _ => {
                            self.err("E0005", "expected `,` or `)` in pipe call arguments");
                            return None;
                        }
                    }
                }
            }
            let end = self.prev_span().end;
            lhs = Expr {
                id: self.fresh(),
                span: Span::new(start, end),
                kind: ExprKind::Call { name, args },
            };
        }
        Some(lhs)
    }

    fn parse_or(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_coalesce()?;
        loop {
            if !matches!(self.peek_next(), Tok::OrOr | Tok::Or) {
                break;
            }
            self.skip_nls();
            self.bump();
            let rhs = self.parse_coalesce()?;
            lhs = self.binary(BinOp::Or, lhs, rhs);
        }
        Some(lhs)
    }

    /// `??` nil-coalescing (A4, below `||` like C#): `a ?? b` desugars to
    /// `match a { Some($t) => $t, None => b }` (scrutinee evaluated once).
    /// Spelled with two adjacent `?` tokens (a lone `?` is `Try`).
    fn parse_coalesce(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_and()?;
        loop {
            if !matches!(self.cur(), Tok::Question) {
                break;
            }
            let adjacent = matches!(
                self.toks.get(self.pos + 1).map(|t| &t.kind),
                Some(Tok::Question)
            );
            if !adjacent {
                break;
            }
            self.bump();
            self.bump();
            self.skip_nls();
            let start = lhs.span.start;
            let rhs = self.parse_and()?;
            let end = rhs.span.end;
            let span = Span::new(start, end);
            let tname = self.tmp_name();
            let svar = Expr {
                id: self.fresh(),
                span,
                kind: ExprKind::Var(tname.clone()),
            };
            let arm_span = Span::new(end, end);
            let some_arm = MatchArm {
                pat: Pat::Variant {
                    ty: None,
                    variant: "Some".to_string(),
                    span,
                    sub: vec![Pat::Bind(tname, span)],
                },
                guard: None,
                body: Block {
                    id: self.fresh(),
                    stmts: vec![],
                    tail: Some(Box::new(svar)),
                    span: arm_span,
                },
                span,
            };
            let none_arm = MatchArm {
                pat: Pat::Variant {
                    ty: None,
                    variant: "None".to_string(),
                    span,
                    sub: vec![],
                },
                guard: None,
                body: Block {
                    id: self.fresh(),
                    stmts: vec![],
                    tail: Some(Box::new(rhs)),
                    span: arm_span,
                },
                span,
            };
            lhs = Expr {
                id: self.fresh(),
                span,
                kind: ExprKind::Match {
                    scrutinee: Box::new(lhs),
                    arms: vec![some_arm, none_arm],
                },
            };
        }
        Some(lhs)
    }

    fn parse_and(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_cmp()?;
        loop {
            if !matches!(self.peek_next(), Tok::AndAnd | Tok::And) {
                break;
            }
            self.skip_nls();
            self.bump();
            let rhs = self.parse_cmp()?;
            lhs = self.binary(BinOp::And, lhs, rhs);
        }
        Some(lhs)
    }

    fn parse_cmp(&mut self) -> Option<Expr> {
        let lhs = self.parse_add()?;
        let mut links: Vec<(BinOp, Expr)> = vec![];
        loop {
            let op = match self.peek_next() {
                Tok::EqEq => BinOp::Eq,
                Tok::BangEq => BinOp::Ne,
                Tok::Lt => BinOp::Lt,
                Tok::LtEq => BinOp::Le,
                Tok::Gt => BinOp::Gt,
                Tok::GtEq => BinOp::Ge,
                _ => break,
            };
            self.skip_nls();
            self.bump();
            links.push((op, self.parse_add()?));
        }
        if links.len() <= 1 {
            return Some(match links.pop() {
                Some((op, rhs)) => self.binary(op, lhs, rhs),
                None => lhs,
            });
        }
        // Chained comparisons (A5): `a < b < c` desugars to
        // `{ val $t0 = b; a < $t0 && $t0 < c }` so middle operands
        // evaluate exactly once.
        let mut operands: Vec<Expr> = vec![lhs];
        let mut ops: Vec<BinOp> = vec![];
        for (op, rhs) in links.drain(..) {
            ops.push(op);
            operands.push(rhs);
        }
        let mut stmts: Vec<Stmt> = vec![];
        let mut vals: Vec<Expr> = vec![operands.remove(0)];
        while operands.len() > 1 {
            let mid = operands.remove(0);
            let mspan = mid.span;
            let tname = self.tmp_name();
            stmts.push(Stmt::Var {
                id: self.fresh(),
                name: tname.clone(),
                name_span: mspan,
                ty: None,
                unit: None,
                init: mid,
                synthetic: true,
                synthetic_writable: false,
                span: mspan,
            });
            vals.push(Expr {
                id: self.fresh(),
                span: mspan,
                kind: ExprKind::Var(tname),
            });
        }
        vals.push(operands.remove(0));
        debug_assert_eq!(vals.len(), ops.len() + 1);
        let mut cond = self.binary(ops[0], vals[0].clone(), vals[1].clone());
        for i in 1..ops.len() {
            let link = self.binary(ops[i], vals[i].clone(), vals[i + 1].clone());
            cond = self.binary(BinOp::And, cond, link);
        }
        let cspan = cond.span;
        Some(Expr {
            id: self.fresh(),
            span: cspan,
            kind: ExprKind::Block(Block {
                id: self.fresh(),
                stmts,
                tail: Some(Box::new(cond)),
                span: cspan,
            }),
        })
    }

    fn parse_add(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_mul()?;
        loop {
            let op = match self.peek_next() {
                Tok::Plus => BinOp::Add,
                Tok::Minus => BinOp::Sub,
                _ => break,
            };
            self.skip_nls();
            self.bump();
            let rhs = self.parse_mul()?;
            lhs = self.binary(op, lhs, rhs);
        }
        Some(lhs)
    }

    fn parse_mul(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_cast()?;
        loop {
            let op = match self.peek_next() {
                Tok::Star => BinOp::Mul,
                Tok::Slash => BinOp::Div,
                Tok::Percent => BinOp::Rem,
                _ => break,
            };
            self.skip_nls();
            self.bump();
            let rhs = self.parse_cast()?;
            lhs = self.binary(op, lhs, rhs);
        }
        Some(lhs)
    }

    /// `as` conversions bind tighter than `*` (D5 precedence).
    /// `as @unit` asserts/converts dimension, keeping the operand type.
    fn parse_cast(&mut self) -> Option<Expr> {
        let mut expr = self.parse_unary()?;
        loop {
            if !matches!(self.peek_next(), Tok::As) {
                break;
            }
            self.skip_nls();
            self.bump(); // as
            if matches!(self.cur(), Tok::At) {
                self.bump();
                let unit = self.parse_unit_expr()?;
                let end = self.prev_span().end;
                let start = expr.span.start;
                expr = Expr {
                    id: self.fresh(),
                    span: Span::new(start, end),
                    kind: ExprKind::AsUnit {
                        expr: Box::new(expr),
                        unit: Box::new(unit),
                    },
                };
                continue;
            }
            let target_span = self.cur_span();
            let target = self.parse_type()?;
            let end = target_span.end;
            let start = expr.span.start;
            expr = Expr {
                id: self.fresh(),
                span: Span::new(start, end),
                kind: ExprKind::Cast {
                    expr: Box::new(expr),
                    target,
                    target_span,
                    from_suffix: false,
                },
            };
        }
        Some(expr)
    }

    fn parse_unary(&mut self) -> Option<Expr> {
        self.with_depth(|p| p.parse_unary_inner())
    }

    fn parse_unary_inner(&mut self) -> Option<Expr> {
        self.skip_nls();
        match self.cur() {
            Tok::Minus => {
                let s = self.cur_span().start;
                self.bump();
                let e = self.parse_unary()?;
                let end = e.span.end;
                Some(Expr {
                    id: self.fresh(),
                    span: Span::new(s, end),
                    kind: ExprKind::Unary {
                        op: UnOp::Neg,
                        expr: Box::new(e),
                    },
                })
            }
            Tok::Bang | Tok::Not => {
                let s = self.cur_span().start;
                self.bump();
                let e = self.parse_unary()?;
                let end = e.span.end;
                Some(Expr {
                    id: self.fresh(),
                    span: Span::new(s, end),
                    kind: ExprKind::Unary {
                        op: UnOp::Not,
                        expr: Box::new(e),
                    },
                })
            }
            Tok::Ident(k)
                if (k == "borrow" || k == "inout")
                    && matches!(
                        self.toks.get(self.pos + 1).map(|t| &t.kind),
                        Some(Tok::Ident(_) | Tok::LParen | Tok::Star | Tok::Self_)
                    ) =>
            {
                let mutable = k == "inout";
                let s = self.cur_span().start;
                self.bump();
                let e = self.parse_unary()?;
                let end = e.span.end;
                Some(Expr {
                    id: self.fresh(),
                    span: Span::new(s, end),
                    kind: ExprKind::AddrOf {
                        expr: Box::new(e),
                        mutable,
                    },
                })
            }
            Tok::Amp | Tok::AmpMut => {
                let mutable = matches!(self.cur(), Tok::AmpMut);
                let s = self.cur_span().start;
                self.bump();
                let mut mutable = mutable;
                if !mutable && matches!(self.cur(), Tok::Mut) {
                    self.bump();
                    mutable = true;
                }
                let e = self.parse_unary()?;
                let end = e.span.end;
                Some(Expr {
                    id: self.fresh(),
                    span: Span::new(s, end),
                    kind: ExprKind::AddrOf {
                        expr: Box::new(e),
                        mutable,
                    },
                })
            }
            Tok::Star => {
                let s = self.cur_span().start;
                self.bump();
                let e = self.parse_unary()?;
                let end = e.span.end;
                Some(Expr {
                    id: self.fresh(),
                    span: Span::new(s, end),
                    kind: ExprKind::Unary {
                        op: UnOp::Deref,
                        expr: Box::new(e),
                    },
                })
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Option<Expr> {
        let mut e = self.parse_primary()?;
        loop {
            match self.cur() {
                Tok::LParen => {
                    // call: only plain `name(args)` in 0.1.0
                    match &e.kind {
                        ExprKind::Var(name) => {
                            let name = name.clone();
                            self.bump();
                            let mut args = vec![];
                            loop {
                                self.skip_nls();
                                if matches!(self.cur(), Tok::RParen) {
                                    self.bump();
                                    break;
                                }
                                let a = self.parse_expr()?;
                                args.push(a);
                                self.skip_nls();
                                match self.cur() {
                                    Tok::Comma => {
                                        self.bump();
                                    }
                                    Tok::RParen => {}
                                    _ => {
                                        self.err("E0005", "expected `,` or `)` in call arguments");
                                        return None;
                                    }
                                }
                            }
                            let end = self.prev_span().end;
                            // Multi-arg `println`/`print` (A3): desugar to a
                            // block of single-arg calls (same Unit type).
                            if (name == "println" || name == "print") && args.len() > 1 {
                                let start = e.span.start;
                                let stmts = args
                                    .into_iter()
                                    .map(|a| {
                                        let aspan = a.span;
                                        Stmt::Expr {
                                            id: self.fresh(),
                                            expr: Expr {
                                                id: self.fresh(),
                                                span: aspan,
                                                kind: ExprKind::Call {
                                                    name: name.clone(),
                                                    args: vec![a],
                                                },
                                            },
                                            span: aspan,
                                        }
                                    })
                                    .collect();
                                e = Expr {
                                    id: self.fresh(),
                                    span: Span::new(start, end),
                                    kind: ExprKind::Block(Block {
                                        id: self.fresh(),
                                        stmts,
                                        tail: None,
                                        span: Span::new(start, end),
                                    }),
                                };
                            } else {
                                e = Expr {
                                    id: self.fresh(),
                                    span: Span::new(e.span.start, end),
                                    kind: ExprKind::Call { name, args },
                                };
                            }
                        }
                        _ => {
                            self.err(
                                "E0005",
                                "only direct function calls are supported in Cremona 0.1.0",
                            );
                            return None;
                        }
                    }
                }
                Tok::Question => {
                    // `??` belongs to parse_coalesce (looser): a `?` that
                    // starts exactly two in a row is left for it (`a???b`
                    // still parses as `(a?) ?? b`).
                    let q2 = matches!(
                        self.toks.get(self.pos + 1).map(|t| &t.kind),
                        Some(Tok::Question)
                    );
                    let q3 = matches!(
                        self.toks.get(self.pos + 2).map(|t| &t.kind),
                        Some(Tok::Question)
                    );
                    if q2 && !q3 {
                        break;
                    }
                    self.bump();
                    let end = self.prev_span().end;
                    e = Expr {
                        id: self.fresh(),
                        span: Span::new(e.span.start, end),
                        kind: ExprKind::Try { expr: Box::new(e) },
                    };
                }
                Tok::DotQuestion => {
                    // `base?.field` (methods via `?.(` stay E0800 until Phase F).
                    self.bump();
                    match self.cur().clone() {
                        Tok::Ident(field) => {
                            let fspan = self.cur_span();
                            self.bump();
                            if matches!(self.cur(), Tok::LParen) {
                                self.err(
                                    "E0800",
                                    "method calls are not yet supported in Cremona 0.1.0",
                                );
                                return None;
                            }
                            let end = fspan.end;
                            e = Expr {
                                id: self.fresh(),
                                span: Span::new(e.span.start, end),
                                kind: ExprKind::OptField {
                                    base: Box::new(e),
                                    field,
                                    field_span: fspan,
                                },
                            };
                        }
                        _ => {
                            self.err("E0005", "expected field name after `?.`");
                            return None;
                        }
                    }
                }
                Tok::Dot => {
                    // `.name` / `.0` = struct field access;
                    // `.name(` = method call (Phase F).
                    // `f.(v)` = broadcast sugar (J2): `map(v, f)` over a
                    // named function (closures deferred, like `map`).
                    self.bump();
                    if matches!(self.cur(), Tok::LParen) {
                        let fname = match &e.kind {
                            ExprKind::Var(n) => n.clone(),
                            _ => {
                                self.err("E0005", "broadcast needs a named function (`f.(v)`)");
                                return None;
                            }
                        };
                        self.bump();
                        let mut bargs = vec![];
                        loop {
                            self.skip_nls();
                            if matches!(self.cur(), Tok::RParen) {
                                self.bump();
                                break;
                            }
                            bargs.push(self.parse_expr()?);
                            self.skip_nls();
                            match self.cur() {
                                Tok::Comma => {
                                    self.bump();
                                }
                                Tok::RParen => {}
                                _ => {
                                    self.err("E0005", "expected `,` or `)` in broadcast arguments");
                                    return None;
                                }
                            }
                        }
                        if bargs.len() != 1 {
                            self.err(
                                "E0005",
                                "broadcast takes exactly one vector (`f.(v)`; zipping is deferred)",
                            );
                            return None;
                        }
                        let end = self.prev_span().end;
                        let v = bargs.remove(0);
                        e = Expr {
                            id: self.fresh(),
                            span: Span::new(e.span.start, end),
                            kind: ExprKind::Call {
                                name: "map".to_string(),
                                args: vec![
                                    v,
                                    Expr {
                                        id: self.fresh(),
                                        span: Span::new(e.span.start, end),
                                        kind: ExprKind::Var(fname),
                                    },
                                ],
                            },
                        };
                        continue;
                    }
                    let (field, fspan) = match self.cur().clone() {
                        Tok::Ident(field) => {
                            let fspan = self.cur_span();
                            self.bump();
                            (field, fspan)
                        }
                        // Tuple field access `pair.0` (lexer produces IntLit).
                        Tok::IntLit(n) => {
                            let fspan = self.cur_span();
                            self.bump();
                            (format!("_{}", n), fspan)
                        }
                        _ => {
                            self.err("E0005", "expected field name after `.`");
                            return None;
                        }
                    };
                    if matches!(self.cur(), Tok::LParen) {
                        // `recv.method(args)` - 0.1.0 resolves `Vec` methods in
                        // sema; anything else is E0401 there.
                        self.bump();
                        let mut args = vec![];
                        loop {
                            self.skip_nls();
                            if matches!(self.cur(), Tok::RParen) {
                                self.bump();
                                break;
                            }
                            args.push(self.parse_expr()?);
                            self.skip_nls();
                            match self.cur() {
                                Tok::Comma => {
                                    self.bump();
                                }
                                Tok::RParen => {}
                                _ => {
                                    self.err("E0005", "expected `,` or `)` in call arguments");
                                    return None;
                                }
                            }
                        }
                        let end = self.prev_span().end;
                        e = Expr {
                            id: self.fresh(),
                            span: Span::new(e.span.start, end),
                            kind: ExprKind::Method {
                                receiver: Box::new(e),
                                method: field,
                                method_span: fspan,
                                args,
                            },
                        };
                        // Postfix loop continues (chained `.a.b()`)
                        continue;
                    }
                    let end = fspan.end;
                    e = Expr {
                        id: self.fresh(),
                        span: Span::new(e.span.start, end),
                        kind: ExprKind::Field {
                            base: Box::new(e),
                            field,
                            field_span: fspan,
                        },
                    };
                }
                Tok::LBracket => {
                    // `base[idx]` element access (J1); `base[^k]` indexes
                    // from the end (A6): `base[base.len() - (k as Int64)]`.
                    // `base[i, j]` reads a `Mat` element (MAT-01). `base[lo:hi]`
                    // slices (Batch 2): desugared to the `slice` method so no
                    // new AST/ownership paths apply.
                    self.bump();
                    self.skip_nls();
                    let from_end = matches!(self.cur(), Tok::Caret);
                    if from_end {
                        self.bump();
                        self.skip_nls();
                    }
                    let first = self.parse_expr()?;
                    self.skip_nls();
                    if matches!(self.cur(), Tok::Colon) {
                        if from_end {
                            self.err("E0005", "cannot mix `^` with slice bounds");
                            return None;
                        }
                        self.bump();
                        self.skip_nls();
                        let hi = self.parse_expr()?;
                        self.skip_nls();
                        if !matches!(self.cur(), Tok::RBracket) {
                            self.err("E0005", "expected `]` after slice expression");
                            return None;
                        }
                        self.bump();
                        let end = self.prev_span().end;
                        e = Expr {
                            id: self.fresh(),
                            span: Span::new(e.span.start, end),
                            kind: ExprKind::Method {
                                receiver: Box::new(e),
                                method: "slice".to_string(),
                                method_span: Span::new(first.span.start, end),
                                args: vec![first, hi],
                            },
                        };
                        continue;
                    }
                    let mut raw_indices = vec![first];
                    loop {
                        self.skip_nls();
                        if !matches!(self.cur(), Tok::Comma) {
                            break;
                        }
                        if from_end {
                            self.err("E0005", "`^` indexing accepts exactly one index");
                            return None;
                        }
                        self.bump();
                        self.skip_nls();
                        raw_indices.push(self.parse_expr()?);
                    }
                    self.skip_nls();
                    if !matches!(self.cur(), Tok::RBracket) {
                        self.err("E0005", "expected `]` after index expression");
                        return None;
                    }
                    self.bump();
                    let end = self.prev_span().end;
                    let indices = if from_end {
                        let idx = raw_indices.pop().expect("one index");
                        let kspan = idx.span;
                        let as_i64 = Expr {
                            id: self.fresh(),
                            span: kspan,
                            kind: ExprKind::Cast {
                                expr: Box::new(idx),
                                target: Ty::Int64,
                                target_span: kspan,
                                from_suffix: false,
                            },
                        };
                        let len_span = Span::new(e.span.start, end);
                        let len = Expr {
                            id: self.fresh(),
                            span: len_span,
                            kind: ExprKind::Method {
                                receiver: Box::new(e.clone()),
                                method: "len".to_string(),
                                method_span: len_span,
                                args: vec![],
                            },
                        };
                        vec![self.binary(BinOp::Sub, len, as_i64)]
                    } else {
                        raw_indices
                    };
                    e = Expr {
                        id: self.fresh(),
                        span: Span::new(e.span.start, end),
                        kind: ExprKind::Index {
                            base: Box::new(e),
                            indices,
                        },
                    };
                }
                _ => break,
            }
        }
        Some(e)
    }

    fn parse_unsafe_expr(&mut self, start: usize) -> Option<Expr> {
        self.skip_nls();
        let safety = self.parse_safety_clause();
        if safety.is_none() {
            self.warn_unsafe(Span::new(start, start + 6));
        }
        match self.cur().clone() {
            Tok::LBrace => {
                let block = self.parse_block()?;
                let end = block.span.end;
                Some(Expr {
                    id: self.fresh(),
                    span: Span::new(start, end),
                    kind: ExprKind::UnsafeBlock {
                        body: block,
                        safety,
                    },
                })
            }
            Tok::Ident(w) if w == "asm" => {
                self.bump();
                self.parse_inline_asm(start, safety)
            }
            Tok::Ident(w) if w == "rust" || w == "kotlin" => {
                let lang = if w == "rust" {
                    ForeignLang::Rust
                } else {
                    ForeignLang::Kotlin
                };
                self.bump();
                self.parse_inline_foreign(start, lang, safety)
            }
            _ => {
                self.err(
                    "E0005",
                    "expected `{ ... }`, `asm(...)`, `rust`, or `kotlin` after `unsafe`",
                );
                None
            }
        }
    }

    /// Optional `safety "why this is sound"` clause after `unsafe`.
    fn parse_safety_clause(&mut self) -> Option<String> {
        self.skip_nls();
        if matches!(self.cur(), Tok::Ident(w) if w == "safety") {
            let save = self.pos;
            self.bump();
            self.skip_nls();
            if let Tok::StrLit(s) = self.cur().clone() {
                self.bump();
                Some(s)
            } else {
                self.pos = save;
                None
            }
        } else {
            None
        }
    }

    /// W1007: bare `unsafe` with no `safety` clause. `mode exp` promotes it to E0011.
    fn warn_unsafe(&mut self, sp: Span) {
        if self.mode == Mode::Exp {
            self.errs.push(
                Diagnostic::error(
                    "E0011",
                    sp,
                    "`unsafe` requires a `safety \"...\"` clause in `mode exp`",
                )
                .with_help("state why the operation is sound: `unsafe safety \"...\" { ... }`"),
            );
        } else {
            self.warns.push(
                Diagnostic::warning(
                    "W1007",
                    sp,
                    "`unsafe` is missing a `safety \"...\"` clause",
                )
                .with_help("state why the operation is sound: `unsafe safety \"...\" { ... }`"),
            );
        }
    }

    fn parse_inline_asm(&mut self, start: usize, safety: Option<String>) -> Option<Expr> {
        self.skip_nls();
        if !matches!(self.cur(), Tok::LParen) {
            self.err("E0005", "expected `(` after `unsafe asm`");
            return None;
        }
        self.bump();
        let mut templates = vec![];
        let mut operands = vec![];
        let mut clobbers = vec![];
        let mut options = AsmOptions::default();

        loop {
            self.skip_nls();
            if matches!(self.cur(), Tok::RParen) {
                break;
            }
            match self.cur().clone() {
                Tok::StrLit(s) if operands.is_empty() && clobbers.is_empty() => {
                    self.bump();
                    templates.push(s);
                }
                Tok::Ident(kw) if matches!(kw.as_str(), "in" | "out" | "inout" | "lateout") => {
                    let op_start = self.cur_span().start;
                    let dir = match kw.as_str() {
                        "in" => AsmDir::In,
                        "out" => AsmDir::Out,
                        "inout" => AsmDir::InOut,
                        _ => AsmDir::LateOut,
                    };
                    self.bump();
                    self.skip_nls();
                    if !matches!(self.cur(), Tok::LParen) {
                        self.err("E0005", format!("expected `(` after `{}`", kw));
                        return None;
                    }
                    self.bump();
                    self.skip_nls();
                    let reg_class = match self.cur().clone() {
                        Tok::Ident(c) => {
                            self.bump();
                            c
                        }
                        _ => {
                            self.err("E0005", "expected register class (e.g. `reg`)");
                            return None;
                        }
                    };
                    self.skip_nls();
                    if !matches!(self.cur(), Tok::RParen) {
                        self.err("E0005", "expected `)` after register class");
                        return None;
                    }
                    self.bump();
                    self.skip_nls();
                    let (expr, place) = match dir {
                        AsmDir::In => (Some(self.parse_expr()?), None),
                        AsmDir::Out | AsmDir::InOut | AsmDir::LateOut => {
                            let e = self.parse_expr()?;
                            let p = Self::expr_to_place(&e).or_else(|| {
                                self.err_at(
                                    "E0005",
                                    e.span,
                                    "expected a mutable variable or place for asm output",
                                );
                                None
                            })?;
                            (None, Some(p))
                        }
                    };
                    let op_end = self.prev_span().end;
                    operands.push(AsmOperand::Reg {
                        dir,
                        reg_class,
                        expr,
                        place,
                        span: Span::new(op_start, op_end),
                    });
                }
                Tok::Const => {
                    let op_start = self.cur_span().start;
                    self.bump();
                    let expr = self.parse_expr()?;
                    let op_end = expr.span.end;
                    operands.push(AsmOperand::Const {
                        expr,
                        span: Span::new(op_start, op_end),
                    });
                }
                Tok::Ident(kw) if kw == "clobber" => {
                    self.bump();
                    self.skip_nls();
                    if !matches!(self.cur(), Tok::LParen) {
                        self.err("E0005", "expected `(` after `clobber`");
                        return None;
                    }
                    self.bump();
                    loop {
                        self.skip_nls();
                        if matches!(self.cur(), Tok::RParen) {
                            break;
                        }
                        if let Tok::StrLit(c) = self.cur().clone() {
                            self.bump();
                            clobbers.push(c);
                        } else {
                            self.err("E0005", "expected clobber string literal");
                            return None;
                        }
                        self.skip_nls();
                        if matches!(self.cur(), Tok::Comma) {
                            self.bump();
                        } else {
                            break;
                        }
                    }
                    self.skip_nls();
                    if !matches!(self.cur(), Tok::RParen) {
                        self.err("E0005", "expected `)` after `clobber(...)`");
                        return None;
                    }
                    self.bump();
                }
                Tok::Ident(kw) if kw == "options" => {
                    self.bump();
                    self.skip_nls();
                    if !matches!(self.cur(), Tok::LParen) {
                        self.err("E0005", "expected `(` after `options`");
                        return None;
                    }
                    self.bump();
                    loop {
                        self.skip_nls();
                        if matches!(self.cur(), Tok::RParen) {
                            break;
                        }
                        if let Tok::Ident(opt) = self.cur().clone() {
                            self.bump();
                            match opt.as_str() {
                                "pure" => options.pure = true,
                                "nomem" => options.nomem = true,
                                "readonly" => options.readonly = true,
                                "nostack" => options.nostack = true,
                                "preserves_flags" => options.preserves_flags = true,
                                "att_syntax" => options.att_syntax = true,
                                _ => {
                                    self.err("E0005", format!("unknown asm option `{}`", opt));
                                }
                            }
                        } else {
                            self.err("E0005", "expected asm option name");
                            return None;
                        }
                        self.skip_nls();
                        if matches!(self.cur(), Tok::Comma) {
                            self.bump();
                        } else {
                            break;
                        }
                    }
                    self.skip_nls();
                    if !matches!(self.cur(), Tok::RParen) {
                        self.err("E0005", "expected `)` after `options(...)`");
                        return None;
                    }
                    self.bump();
                }
                _ => {
                    self.err("E0005", "unexpected token in `unsafe asm(...)`");
                    return None;
                }
            }
            self.skip_nls();
            if matches!(self.cur(), Tok::Comma) {
                self.bump();
            } else {
                break;
            }
        }
        self.skip_nls();
        if !matches!(self.cur(), Tok::RParen) {
            self.err("E0005", "expected `)` to close `unsafe asm(...)`");
            return None;
        }
        let end = self.cur_span().end;
        self.bump();
        Some(Expr {
            id: self.fresh(),
            span: Span::new(start, end),
            kind: ExprKind::InlineAsm(Box::new(InlineAsm {
                templates,
                operands,
                clobbers,
                options,
                safety,
            })),
        })
    }

    fn parse_inline_foreign(
        &mut self,
        start: usize,
        lang: ForeignLang,
        safety: Option<String>,
    ) -> Option<Expr> {
        self.skip_nls();
        let mut args = vec![];
        if matches!(self.cur(), Tok::LParen) {
            self.bump();
            loop {
                self.skip_nls();
                if matches!(self.cur(), Tok::RParen) {
                    break;
                }
                let (name, name_span) = match self.cur().clone() {
                    Tok::Ident(n) => {
                        let sp = self.cur_span();
                        self.bump();
                        (n, sp)
                    }
                    _ => {
                        self.err("E0005", "expected capture parameter name");
                        return None;
                    }
                };
                self.skip_nls();
                if !matches!(self.cur(), Tok::Colon) {
                    self.err("E0005", "expected `:` after capture parameter name");
                    return None;
                }
                self.bump();
                let ty = self.parse_type()?;
                self.skip_nls();
                if !matches!(self.cur(), Tok::Eq) {
                    self.err("E0005", "expected `=` and capture expression");
                    return None;
                }
                self.bump();
                let expr = self.parse_expr()?;
                args.push(ForeignArg {
                    name,
                    name_span,
                    ty,
                    expr,
                });
                self.skip_nls();
                if matches!(self.cur(), Tok::Comma) {
                    self.bump();
                } else {
                    break;
                }
            }
            self.skip_nls();
            if !matches!(self.cur(), Tok::RParen) {
                self.err("E0005", "expected `)` to close capture list");
                return None;
            }
            self.bump();
        }
        self.skip_nls();
        let (ret, ret_span) = if matches!(self.cur(), Tok::Arrow) {
            self.bump();
            let sp = self.cur_span();
            let ty = self.parse_type()?;
            (ty, Span::new(sp.start, self.prev_span().end))
        } else {
            (Ty::Unit, self.cur_span())
        };
        self.skip_nls();
        match self.cur().clone() {
            Tok::ForeignBody(b) => {
                let end = self.cur_span().end;
                self.bump();
                Some(Expr {
                    id: self.fresh(),
                    span: Span::new(start, end),
                    kind: ExprKind::InlineForeign(Box::new(InlineForeign {
                        lang,
                        args,
                        ret,
                        ret_span,
                        body: b,
                        safety,
                    })),
                })
            }
            _ => {
                self.err("E0005", "expected `{ ... }` foreign code block");
                None
            }
        }
    }

fn expr_to_place(e: &Expr) -> Option<Place> {
    match &e.kind {
        ExprKind::Var(n) => Some(Place::Var(n.clone(), e.span)),
        ExprKind::Field { base, field, .. } => Some(Place::Field {
            base: Box::new(Self::expr_to_place(base)?),
            field: field.clone(),
            span: e.span,
        }),
        ExprKind::Index { base, indices } => Some(Place::Index {
            base: Box::new(Self::expr_to_place(base)?),
            indices: indices.clone(),
            span: e.span,
        }),
        ExprKind::Unary {
            op: UnOp::Deref,
            expr,
        } => Some(Place::Deref {
            inner: Box::new(Self::expr_to_place(expr)?),
            span: e.span,
        }),
        _ => None,
    }
}

    fn parse_primary(&mut self) -> Option<Expr> {
        self.skip_nls();
        let sp = self.cur_span();
        match self.cur().clone() {
            Tok::Unsafe => {
                let u_start = self.cur_span().start;
                self.bump();
                self.parse_unsafe_expr(u_start)
            }
            Tok::IntLit(v) => {
                self.bump();
                // Numeric suffix (C1): pins the literal type via a cast node
                // (sema/codegen already fold `as` on literals).
                let mut expr = Expr {
                    id: self.fresh(),
                    span: sp,
                    kind: ExprKind::Int(v),
                };
                if let Tok::IntSuffix(k) = self.cur().clone() {
                    let sspan = self.cur_span();
                    self.bump();
                    let end = self.prev_span().end;
                    let target = match k {
                        crate::token::NumSuffix::I64 => {
                            self.warn_suffix(sspan, "i64");
                            Ty::Int64
                        }
                        crate::token::NumSuffix::I32 => {
                            if v > i32::MAX as i64 || v < i32::MIN as i64 {
                                self.err_at(
                                    "E0201",
                                    Span::new(sp.start, end),
                                    format!("integer literal `{}` out of range for `Int32`", v),
                                );
                                return None;
                            }
                            self.warn_suffix(sspan, "i32");
                            Ty::Int32
                        }
                        crate::token::NumSuffix::F64 => {
                            self.err_at(
                                "E0010",
                                Span::new(sp.start, end),
                                "`f64` suffix needs a float literal",
                            );
                            return None;
                        }
                    };
                    expr = Expr {
                        id: self.fresh(),
                        span: Span::new(sp.start, end),
                        kind: ExprKind::Cast {
                            expr: Box::new(expr),
                            target,
                            target_span: Span::new(sp.start, end),
                            from_suffix: true,
                        },
                    };
                }
                Some(expr)
            }
            Tok::FloatLit(v) => {
                self.bump();
                // `f64` is already the float type: accept and ignore.
                if matches!(self.cur(), Tok::IntSuffix(_)) {
                    if !matches!(self.cur(), Tok::IntSuffix(crate::token::NumSuffix::F64)) {
                        self.err_at(
                            "E0010",
                            self.cur_span(),
                            "`i32`/`i64` suffix needs an integer literal",
                        );
                        return None;
                    }
                    let sspan = self.cur_span();
                    self.warn_suffix(sspan, "f64");
                    self.bump();
                }
                Some(Expr {
                    id: self.fresh(),
                    span: sp,
                    kind: ExprKind::Float(v),
                })
            }
            Tok::True => {
                self.bump();
                Some(Expr {
                    id: self.fresh(),
                    span: sp,
                    kind: ExprKind::Bool(true),
                })
            }
            Tok::False => {
                self.bump();
                Some(Expr {
                    id: self.fresh(),
                    span: sp,
                    kind: ExprKind::Bool(false),
                })
            }
            Tok::StrLit(s) => {
                self.bump();
                let first = Expr {
                    id: self.fresh(),
                    span: sp,
                    kind: ExprKind::Str(s),
                };
                self.parse_interp_rest(first, sp)
            }
            // A string that starts with interpolation (`"${x}..."`): the
            // lexer emits no leading literal, so seed with `""`.
            Tok::InterpBegin => {
                let first = Expr {
                    id: self.fresh(),
                    span: sp,
                    kind: ExprKind::Str(String::new()),
                };
                self.parse_interp_rest(first, sp)
            }
            Tok::CharLit(_) => {
                self.err(
                    "E0800",
                    "character literals are not yet supported in Cremona 0.1.0",
                );
                None
            }
            Tok::Ident(name) => {
                // `address(of: x)` - primary raw pointer acquisition.
                if name == "address"
                    && matches!(self.toks.get(self.pos + 1).map(|t| &t.kind), Some(Tok::LParen))
                    && matches!(self.toks.get(self.pos + 2).map(|t| &t.kind), Some(Tok::Ident(k)) if k == "of")
                    && matches!(self.toks.get(self.pos + 3).map(|t| &t.kind), Some(Tok::Colon))
                {
                    self.bump(); // address
                    self.bump(); // (
                    self.bump(); // of
                    self.bump(); // :
                    self.skip_nls();
                    let inner = self.parse_expr()?;
                    self.skip_nls();
                    self.expect(Tok::RParen, "expected `)` after `address(of: ...)`")?;
                    let end = self.prev_span().end;
                    return Some(Expr {
                        id: self.fresh(),
                        span: Span::new(sp.start, end),
                        kind: ExprKind::RawAddrOf {
                            expr: Box::new(inner),
                        },
                    });
                }
                // `borrow(x)` / `borrow_mut(x)` - primary safe borrowing syntax.
                if (name == "borrow" || name == "borrow_mut")
                    && matches!(self.toks.get(self.pos + 1).map(|t| &t.kind), Some(Tok::LParen))
                {
                    let mutable = name == "borrow_mut";
                    self.bump(); // borrow / borrow_mut
                    self.bump(); // (
                    self.skip_nls();
                    let inner = self.parse_expr()?;
                    self.skip_nls();
                    self.expect(Tok::RParen, "expected `)` after borrow argument")?;
                    let end = self.prev_span().end;
                    return Some(Expr {
                        id: self.fresh(),
                        span: Span::new(sp.start, end),
                        kind: ExprKind::AddrOf {
                            expr: Box::new(inner),
                            mutable,
                        },
                    });
                }
                // `vec![...]` - the sole builtin macro (homogeneous elements).
                if name == "vec" {
                    let save = self.pos;
                    self.bump();
                    if matches!(self.cur(), Tok::Bang) {
                        self.bump();
                        self.expect(Tok::LBracket, "expected `[` after `vec!`")?;
                        let mut elems = vec![];
                        loop {
                            self.skip_nls();
                            if matches!(self.cur(), Tok::RBracket) {
                                self.bump();
                                break;
                            }
                            let first = self.parse_expr()?;
                            self.skip_nls();
                            if matches!(self.cur(), Tok::Semi) {
                                self.bump();
                                self.skip_nls();
                                let count = match self.cur() {
                                    Tok::IntLit(n) if *n >= 0 => {
                                        let n = *n;
                                        self.bump();
                                        n
                                    }
                                    _ => {
                                        self.err(
                                            "E0005",
                                            "expected a non-negative integer literal after `;` in `vec![value; n]`",
                                        );
                                        return None;
                                    }
                                };
                                self.skip_nls();
                                self.expect(Tok::RBracket, "expected `]` after `vec![value; n]`")?;
                                let len = usize::try_from(count).ok()?;
                                let end = self.prev_span().end;
                                return Some(Expr {
                                    id: self.fresh(),
                                    span: Span::new(sp.start, end),
                                    kind: ExprKind::VecRepeat {
                                        value: Box::new(first),
                                        len,
                                    },
                                });
                            }
                            elems.push(first);
                            match self.cur() {
                                Tok::Comma => {
                                    self.bump();
                                }
                                Tok::RBracket => {}
                                _ => {
                                    self.err("E0005", "expected `,` or `]` in `vec![...]`");
                                    return None;
                                }
                            }
                        }
                        let end = self.prev_span().end;
                        return Some(Expr {
                            id: self.fresh(),
                            span: Span::new(sp.start, end),
                            kind: ExprKind::VecMacro { elems },
                        });
                    }
                    self.pos = save;
                }
                self.bump();
                // `Vec<T>::with_capacity(n)`, `ArrayD<T>::...`, and
                // `Array<T, N>::...` associated constructors. Other associated
                // calls remain parse errors until a real namespace exists.
                if matches!(
                    name.as_str(),
                    "Vec" | "ArrayD" | "Array" | "Arena" | "Map" | "BoundedVec" | "BoundedString"
                ) && matches!(self.cur(), Tok::Lt)
                {
                    self.bump();
                    let mut type_args = vec![];
                    let assoc_base = if name == "Array" {
                        self.skip_nls();
                        type_args.push(self.parse_type()?);
                        self.skip_nls();
                        self.expect(Tok::Comma, "expected `,` between element type and rank")?;
                        self.skip_nls();
                        let rank = self.parse_array_rank()?;
                        self.skip_nls();
                        self.expect(Tok::Gt, "expected `>` after array rank")?;
                        format!("Array{}", rank)
                    } else if name == "Vec" {
                        self.skip_nls();
                        type_args.push(self.parse_type()?);
                        self.skip_nls();
                        if matches!(self.cur(), Tok::Gt) {
                            self.bump();
                            "Vec".to_string()
                        } else {
                            self.expect(Tok::Comma, "expected `,` or `>` in `Vec<...>`")?;
                            self.skip_nls();
                            let mut cap_opt: Option<usize> = None;
                            let mut region_opt: Option<String> = None;
                            if self.at_ident("Capacity") {
                                self.bump();
                                self.skip_nls();
                                self.expect(Tok::Lt, "expected `<` after `Capacity`")?;
                                self.skip_nls();
                                let cap = self.parse_bounded_cap("Capacity")?;
                                self.skip_nls();
                                self.expect(Tok::Gt, "expected `>` after `Capacity`")?;
                                cap_opt = Some(cap);
                                self.skip_nls();
                                if matches!(self.cur(), Tok::Comma) {
                                    self.bump();
                                    self.skip_nls();
                                    let (rname, _) = self.expect_ident("allocation region name")?;
                                    region_opt = Some(rname);
                                }
                            } else {
                                let (rname, _) = self.expect_ident("`Capacity<N>` or allocation region name")?;
                                region_opt = Some(rname);
                            }
                            self.skip_nls();
                            self.expect(Tok::Gt, "expected `>` after `Vec` storage parameters")?;
                            match (cap_opt, region_opt.as_deref()) {
                                (Some(cap), None | Some("Stack")) => format!("BoundedVec{}", cap),
                                (Some(cap), Some(region)) => format!("BoundedRegionVec_{}_{}", cap, region),
                                (None, Some("Heap")) => "Vec".to_string(),
                                (None, Some(region)) => format!("ArenaVec_{}", region),
                                (None, None) => unreachable!(),
                            }
                        }
                    } else if name == "BoundedVec" {
                        self.skip_nls();
                        type_args.push(self.parse_type()?);
                        self.skip_nls();
                        self.expect(Tok::Comma, "expected `,` between element type and capacity")?;
                        self.skip_nls();
                        let cap = self.parse_bounded_cap("BoundedVec")?;
                        self.skip_nls();
                        self.expect(Tok::Gt, "expected `>` after BoundedVec capacity")?;
                        format!("BoundedVec{}", cap)
                    } else if name == "BoundedString" {
                        self.skip_nls();
                        let cap = self.parse_bounded_cap("BoundedString")?;
                        self.skip_nls();
                        self.expect(Tok::Gt, "expected `>` after BoundedString capacity")?;
                        format!("BoundedString{}", cap)
                    } else {
                        loop {
                            self.skip_nls();
                            type_args.push(self.parse_type()?);
                            self.skip_nls();
                            match self.cur() {
                                Tok::Comma => {
                                    self.bump();
                                }
                                Tok::Gt => {
                                    self.bump();
                                    break;
                                }
                                _ => {
                                    self.err("E0005", "expected `,` or `>` in type arguments");
                                    return None;
                                }
                            }
                        }
                        name.clone()
                    };
                    return self.parse_assoc_tail(assoc_base, sp, type_args, sp.start);
                }
                // `StringIndex::new()` / `StringIndex.new()`: built-in zero-arity constructor.
                if name == "StringIndex" && matches!(self.cur(), Tok::ColonColon | Tok::Dot) {
                    return self.parse_assoc_tail("StringIndex".to_string(), sp, vec![], sp.start);
                }
                // `Map::new()` / `Map.new()`: alias for `Map<String,Int64>` = `StringIndex`.
                if name == "Map" && matches!(self.cur(), Tok::ColonColon | Tok::Dot) {
                    return self.parse_assoc_tail("Map".to_string(), sp, vec![], sp.start);
                }
                // `Bytes::from_string(...)` / `Bytes.from_string(...)`.
                if name == "Bytes" && matches!(self.cur(), Tok::ColonColon | Tok::Dot) {
                    return self.parse_assoc_tail("Bytes".to_string(), sp, vec![], sp.start);
                }
                // `String::from_bytes(...)` / `String.from_bytes(...)`.
                if name == "String" && matches!(self.cur(), Tok::ColonColon | Tok::Dot) {
                    return self.parse_assoc_tail("String".to_string(), sp, vec![], sp.start);
                }
                // Phase 7 SIMD `F64x4.splat` / `I32x8.splat`.
                if name == "Pair" && matches!(self.cur(), Tok::ColonColon | Tok::Dot) {
                    return self.parse_assoc_tail(name.clone(), sp, vec![], sp.start);
                }
                if (name == "F64x4" || name == "I32x8") && matches!(self.cur(), Tok::ColonColon | Tok::Dot) {
                    return self.parse_assoc_tail(name.clone(), sp, vec![], sp.start);
                }
                // `Type::Variant(args)` - enum variant construction.
                if matches!(self.cur(), Tok::ColonColon) {
                    self.bump();
                    let (vname, vspan) = self.expect_ident("variant name")?;
                    let mut args = vec![];
                    if matches!(self.cur(), Tok::LParen) {
                        self.bump();
                        loop {
                            self.skip_nls();
                            if matches!(self.cur(), Tok::RParen) {
                                self.bump();
                                break;
                            }
                            args.push(self.parse_expr()?);
                            self.skip_nls();
                            match self.cur() {
                                Tok::Comma => {
                                    self.bump();
                                }
                                Tok::RParen => {}
                                _ => {
                                    self.err("E0005", "expected `,` or `)` in variant arguments");
                                    return None;
                                }
                            }
                        }
                    }
                    let end = self.prev_span().end;
                    return Some(Expr {
                        id: self.fresh(),
                        span: Span::new(sp.start, end),
                        kind: ExprKind::Variant {
                            ty: name,
                            ty_span: sp,
                            variant: vname,
                            var_span: vspan,
                            args,
                        },
                    });
                }
                // `Name { field: value, ... }` - struct literal (expression
                // position only; forbidden where `{` opens a block).
                if self.no_struct == 0 && matches!(self.cur(), Tok::LBrace) {
                    self.bump();
                    let mut fields = vec![];
                    loop {
                        self.skip_nls();
                        if matches!(self.cur(), Tok::RBrace) {
                            self.bump();
                            break;
                        }
                        let (fname, fspan) = self.expect_ident("field name")?;
                        self.expect(Tok::Colon, "expected `:` after field name")?;
                        let fexpr = self.parse_expr()?;
                        fields.push((fname, fspan, fexpr));
                        self.skip_nls();
                        match self.cur() {
                            Tok::Comma => {
                                self.bump();
                            }
                            Tok::RBrace => {}
                            _ => {
                                self.err("E0005", "expected `,` or `}` in struct literal");
                                return None;
                            }
                        }
                    }
                    let end = self.prev_span().end;
                    return Some(Expr {
                        id: self.fresh(),
                        span: Span::new(sp.start, end),
                        kind: ExprKind::StructLit {
                            name,
                            name_span: sp,
                            fields,
                        },
                    });
                }
                Some(Expr {
                    id: self.fresh(),
                    span: sp,
                    kind: ExprKind::Var(name),
                })
            }
            Tok::LParen => {
                self.bump();
                self.skip_nls();
                // Restore-before-`?`: the flag must survive inner failures.
                let saved_struct = self.no_struct;
                self.no_struct = 0;
                let inner = self.parse_paren_inner(sp);
                self.no_struct = saved_struct;
                inner
            }
            Tok::If => {
                self.bump();
                let cond = self.parse_nostruct_expr()?;
                let then_b = Box::new(self.parse_block()?);
                let mut else_b = None;
                let save = self.pos;
                self.skip_nls();
                if matches!(self.cur(), Tok::Else) {
                    self.bump();
                    if matches!(self.cur(), Tok::If) {
                        let e = self.parse_stmt_if_rest()?;
                        let esp = e.span;
                        else_b = Some(Box::new(Block {
                            id: self.fresh(),
                            stmts: vec![],
                            tail: Some(Box::new(e)),
                            span: esp,
                        }));
                    } else {
                        else_b = Some(Box::new(self.parse_block()?));
                    }
                } else {
                    self.pos = save;
                }
                let end = else_b
                    .as_ref()
                    .map(|b| b.span.end)
                    .unwrap_or(then_b.span.end);
                Some(Expr {
                    id: self.fresh(),
                    span: Span::new(sp.start, end),
                    kind: ExprKind::If {
                        cond: Box::new(cond),
                        then_b,
                        else_b,
                    },
                })
            }
            Tok::Match | Tok::Switch => {
                let is_switch = matches!(self.cur(), Tok::Switch);
                self.bump();
                let (scrutinee, arms) = if is_switch {
                    self.parse_switch()?
                } else {
                    self.parse_match()?
                };
                let end = self.prev_span().end;
                Some(Expr {
                    id: self.fresh(),
                    span: Span::new(sp.start, end),
                    kind: ExprKind::Match {
                        scrutinee: Box::new(scrutinee),
                        arms,
                    },
                })
            }
            Tok::LBrace => {
                self.err(
                    "E0005",
                    "unexpected block; blocks are not expressions in statement position here",
                );
                None
            }
            Tok::Loop => {
                self.bump();
                let body = Box::new(self.parse_block()?);
                let end = body.span.end;
                Some(Expr {
                    id: self.fresh(),
                    span: Span::new(sp.start, end),
                    kind: ExprKind::Loop { body },
                })
            }
            Tok::LBracket => self.parse_bracket_expr(sp),
            t => {
                self.err(
                    "E0005",
                    format!("expected expression, found {}", describe(&t)),
                );
                None
            }
        }
    }

    // ---------- helpers ----------

    fn binary(&mut self, op: BinOp, lhs: Expr, rhs: Expr) -> Expr {
        let start = lhs.span.start;
        let end = rhs.span.end;
        Expr {
            id: self.fresh(),
            span: Span::new(start, end),
            kind: ExprKind::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
        }
    }

    fn fresh(&mut self) -> NodeId {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Hygienic temporary name for desugars (`$t0`, `$t1`, ...).
    fn tmp_name(&mut self) -> String {
        let n = self.tmp;
        self.tmp += 1;
        format!("$t{n}")
    }

    fn cur(&self) -> &Tok {
        match self.toks.get(self.pos) {
            Some(t) => &t.kind,
            None => &Tok::Eof,
        }
    }

    fn cur_span(&self) -> Span {
        self.toks
            .get(self.pos)
            .map(|t| t.span)
            .unwrap_or(Span::empty(usize::MAX / 2))
    }

    fn prev_span(&self) -> Span {
        self.toks
            .get(self.pos.saturating_sub(1))
            .map(|t| t.span)
            .unwrap_or(Span::empty(0))
    }

    fn at_ident(&self, w: &str) -> bool {
        matches!(self.cur(), Tok::Ident(n) if n == w)
    }

    /// True when the current token can start an item (mirrors `parse_item`'s
    /// dispatch). The top-level loop only attempts script-statement parsing
    /// when this is false, so broken items keep their own diagnostics.
    fn at_item_start(&self) -> bool {
        match self.cur() {
            Tok::Fun
            | Tok::Struct
            | Tok::Enum
            | Tok::Pub
            | Tok::Extern
            | Tok::Trait
            | Tok::Impl
            | Tok::Type
            | Tok::Const
            | Tok::Static
            | Tok::Defer
            | Tok::Use
            | Tok::Where
            | Tok::LBracket => true,
            Tok::Unsafe => {
                let mut j = self.pos + 1;
                while matches!(self.toks.get(j).map(|t| &t.kind), Some(Tok::Nl)) {
                    j += 1;
                }
                match self.toks.get(j).map(|t| &t.kind) {
                    Some(Tok::Fun | Tok::Struct | Tok::Enum | Tok::Extern) => true,
                    Some(Tok::Ident(w)) if w == "rust" || w == "kotlin" => {
                        let mut k = j + 1;
                        while matches!(self.toks.get(k).map(|t| &t.kind), Some(Tok::Nl)) {
                            k += 1;
                        }
                        matches!(
                            self.toks.get(k).map(|t| &t.kind),
                            Some(Tok::ForeignBody(_))
                        )
                    }
                    _ => false,
                }
            }
            Tok::Ident(w) if w == "import" || w == "module" || w == "region" => true,
            Tok::Ident(w) if w == "global" => self.looks_like_global(),
            _ => false,
        }
    }

    fn bump(&mut self) {
        if self.pos < self.toks.len() {
            self.pos += 1;
        }
    }

    fn skip_nls(&mut self) {
        while matches!(self.cur(), Tok::Nl) {
            self.pos += 1;
        }
    }

    /// Parse an expression that may not start a struct literal (condition /
    /// scrutinee positions where `{` opens a block). Exception-safe: the flag
    /// is always restored, even when parsing fails partway (recovery relies
    /// on it for subsequent items).
    fn parse_nostruct_expr(&mut self) -> Option<Expr> {
        self.no_struct += 1;
        let r = self.parse_expr();
        self.no_struct -= 1;
        r
    }

    /// Enter one recursive-descent level, restoring the counter on every
    /// return path. Exceeding the budget reports E0006 once and fails the
    /// current production, which unwinds without consuming the rest of the
    /// input.
    fn with_depth<T>(&mut self, f: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        if self.depth >= MAX_PARSE_DEPTH {
            self.err(
                "E0006",
                format!("nesting too deep (limit {})", MAX_PARSE_DEPTH),
            );
            return None;
        }
        self.depth += 1;
        let out = f(self);
        self.depth -= 1;
        out
    }

    /// Parse one complete expression plus end-of-input (REPL echo check).
    /// Returns the expression when nothing but newlines follows it.
    pub fn parse_bare_expr(&mut self) -> Option<Expr> {
        self.skip_nls();
        let e = self.parse_expr()?;
        self.skip_nls();
        if !matches!(self.cur(), Tok::Eof) {
            return None;
        }
        if !self.errs.is_empty() {
            return None;
        }
        Some(e)
    }

    /// List comprehension (F2): `[e for x in v]` / `[e for x in v if c]`
    /// desugars to a block that pushes into a hygienic accumulator. The
    /// accumulator needs an expected `Vec<T>` (same rule as `vec![]`),
    /// inherited from an annotated position via the ambient expectation.
    /// Parse `[...]` in primary expression position:
    /// - `[]` -> empty storage-neutral collection literal (`ExprKind::VecMacro { elems: [] }`)
    /// - `[e for x in v (if c)?]` -> comprehension
    /// - `[v; n]` -> repeat collection literal (`ExprKind::VecRepeat`)
    /// - `[e1, e2, ...]` -> storage-neutral collection literal (`ExprKind::VecMacro`)
    fn parse_bracket_expr(&mut self, sp: Span) -> Option<Expr> {
        let start = sp.start;
        self.bump(); // `[`
        self.skip_nls();
        if matches!(self.cur(), Tok::RBracket) {
            self.bump();
            let end = self.prev_span().end;
            return Some(Expr {
                id: self.fresh(),
                span: Span::new(start, end),
                kind: ExprKind::VecMacro { elems: vec![] },
            });
        }
        let first = self.parse_expr()?;
        self.skip_nls();
        match self.cur() {
            Tok::For => self.parse_comprehension_rest(sp, first),
            Tok::Semi => {
                self.bump();
                self.skip_nls();
                let len = match self.cur().clone() {
                    Tok::IntLit(v) if v >= 0 => {
                        self.bump();
                        v as usize
                    }
                    _ => {
                        self.err(
                            "E0005",
                            "expected non-negative integer length after `;` in `[value; n]`",
                        );
                        return None;
                    }
                };
                self.skip_nls();
                self.expect(Tok::RBracket, "expected `]` after `[value; n]`")?;
                let end = self.prev_span().end;
                Some(Expr {
                    id: self.fresh(),
                    span: Span::new(start, end),
                    kind: ExprKind::VecRepeat {
                        value: Box::new(first),
                        len,
                    },
                })
            }
            Tok::Comma | Tok::RBracket => {
                let mut elems = vec![first];
                while matches!(self.cur(), Tok::Comma) {
                    self.bump();
                    self.skip_nls();
                    if matches!(self.cur(), Tok::RBracket) {
                        break;
                    }
                    elems.push(self.parse_expr()?);
                    self.skip_nls();
                }
                self.expect(Tok::RBracket, "expected `]` after collection literal")?;
                let end = self.prev_span().end;
                Some(Expr {
                    id: self.fresh(),
                    span: Span::new(start, end),
                    kind: ExprKind::VecMacro { elems },
                })
            }
            _ => {
                self.err(
                    "E0005",
                    "expected `,`, `;`, `for`, or `]` in collection literal",
                );
                None
            }
        }
    }

    fn parse_comprehension_rest(&mut self, sp: Span, elem: Expr) -> Option<Expr> {
        let start = sp.start;
        self.bump(); // `for`
        self.skip_nls();
        let (var, var_span) = self.expect_ident("loop variable")?;
        self.skip_nls();
        match self.cur() {
            Tok::In => self.bump(),
            _ => {
                self.err("E0005", "expected `in` after loop variable");
                return None;
            }
        }
        let vec = self.parse_nostruct_expr()?;
        let cond = if matches!(self.cur(), Tok::If) {
            self.bump();
            Some(self.parse_nostruct_expr()?)
        } else {
            None
        };
        self.skip_nls();
        self.expect(Tok::RBracket, "expected `]` to close comprehension")?;
        let end = self.prev_span().end;
        let span = Span::new(start, end);
        let acc = self.tmp_name();
        let acc_span = Span::new(start, end);
        let acc_var = |parser: &mut Self| Expr {
            id: parser.fresh(),
            span: acc_span,
            kind: ExprKind::Var(acc.clone()),
        };
        let push_stmt = Stmt::Expr {
            id: self.fresh(),
            expr: Expr {
                id: self.fresh(),
                span: acc_span,
                kind: ExprKind::Method {
                    receiver: Box::new(acc_var(self)),
                    method: "push".to_string(),
                    method_span: acc_span,
                    args: vec![elem],
                },
            },
            span: acc_span,
        };
        // `if c` filters; otherwise the push runs unconditionally via a
        // trivially-true condition (keeps one construction below).
        let filter = cond.unwrap_or_else(|| Expr {
            id: self.fresh(),
            span: acc_span,
            kind: ExprKind::Bool(true),
        });
        let body = Block {
            id: self.fresh(),
            stmts: vec![Stmt::If {
                id: self.fresh(),
                cond: filter,
                then_b: Box::new(Block {
                    id: self.fresh(),
                    stmts: vec![push_stmt],
                    tail: None,
                    span: acc_span,
                }),
                else_b: None,
                span: acc_span,
            }],
            tail: None,
            span: acc_span,
        };
        let acc_init = Expr {
            id: self.fresh(),
            span: acc_span,
            kind: ExprKind::VecMacro { elems: vec![] },
        };
        Some(Expr {
            id: self.fresh(),
            span,
            kind: ExprKind::Block(Block {
                id: self.fresh(),
                stmts: vec![
                    Stmt::Var {
                        id: self.fresh(),
                        name: acc.clone(),
                        name_span: acc_span,
                        ty: None,
                        unit: None,
                        init: acc_init,
                        synthetic: true,
                        synthetic_writable: true,
                        span: acc_span,
                    },
                    Stmt::For {
                        id: self.fresh(),
                        var,
                        var_span,
                        iter: ForIter::Each { vec },
                        body: Box::new(body),
                        span: acc_span,
                    },
                ],
                tail: Some(Box::new(acc_var(self))),
                span,
            }),
        })
    }

    /// Next non-newline token without consuming input (newline-sensitive lookahead).
    /// At bracket depth 0 newlines terminate expressions: a binary operator
    /// starting the next line begins a new statement (`*p` is dereference,
    /// not multiplication). Inside `()`/`[]` newlines are insignificant.
    fn peek_next(&self) -> Tok {
        if self.bracket_depth() == 0 {
            return self.cur().clone();
        }
        let mut p = self.pos;
        while matches!(self.toks.get(p).map(|t| &t.kind), Some(Tok::Nl)) {
            p += 1;
        }
        self.toks.get(p).map(|t| t.kind.clone()).unwrap_or(Tok::Eof)
    }

    /// Round/square bracket depth at the current position, recomputed from
    /// the token stream (robust to speculative save/restore).
    fn bracket_depth(&self) -> i32 {
        let mut d: i32 = 0;
        for t in self.toks.iter().take(self.pos) {
            match &t.kind {
                Tok::LParen | Tok::LBracket => d += 1,
                Tok::RParen | Tok::RBracket => d -= 1,
                _ => {}
            }
        }
        d
    }

    fn skip_balanced(&mut self, open: Tok, close: Tok) {
        let mut depth = 0;
        loop {
            if self.cur() == &open {
                depth += 1;
            } else if self.cur() == &close {
                if depth == 0 {
                    self.bump();
                    return;
                }
                depth -= 1;
            } else if matches!(self.cur(), Tok::Eof) {
                return;
            }
            self.pos += 1;
        }
    }

    fn expect(&mut self, t: Tok, msg: &str) -> Option<()> {
        if self.cur() == &t {
            self.bump();
            Some(())
        } else {
            self.err("E0005", msg);
            None
        }
    }

    fn expect_ident(&mut self, what: &str) -> Option<(String, Span)> {
        match self.cur().clone() {
            Tok::Ident(n) => {
                let s = self.cur_span();
                self.bump();
                Some((n, s))
            }
            _ => {
                self.err(
                    "E0005",
                    format!("expected {}, found {}", what, describe(self.cur())),
                );
                None
            }
        }
    }

    fn expect_semi(&mut self, what: &str) -> Option<()> {
        match self.cur() {
            Tok::Semi => {
                self.bump();
                Some(())
            }
            Tok::Nl => {
                self.bump();
                Some(())
            }
            _ => {
                self.err("E0004", format!("expected `;` or newline after {}", what));
                None
            }
        }
    }

    fn expect_separator(&mut self, what: &str) -> Option<()> {
        match self.cur() {
            Tok::Semi => {
                self.bump();
                self.skip_nls();
                Some(())
            }
            Tok::Nl => {
                self.skip_nls();
                Some(())
            }
            Tok::RBrace | Tok::Eof => Some(()),
            _ => {
                self.err("E0004", format!("expected `;` or newline after {}", what));
                None
            }
        }
    }

    fn expect_separator_opt(&mut self) {
        match self.cur() {
            Tok::Semi => {
                self.bump();
                self.skip_nls();
            }
            Tok::Nl => self.skip_nls(),
            _ => {}
        }
    }

    fn err(&mut self, code: &'static str, msg: impl Into<String>) {
        let sp = self.cur_span();
        self.err_at(code, sp, msg);
    }

    fn err_at(&mut self, code: &'static str, sp: Span, msg: impl Into<String>) {
        // Deduplicate identical consecutive errors to avoid cascades.
        let m = msg.into();
        if let Some(last) = self.errs.last() {
            if last.code == code && last.message == m && last.span == sp {
                return;
            }
        }
        self.errs.push(Diagnostic::error(code, sp, m));
    }

    /// Deprecation warning for a numeric literal suffix (W1006). The span is
    /// the suffix token only, so `cremona fix` can rewrite it safely.
    fn warn_suffix(&mut self, sp: Span, kind: &str) {
        let (msg, help) = if kind == "f64" {
            (
                "the `f64` suffix is redundant; floats are always `Float64`".to_string(),
                "drop the suffix (write `2.5`)".to_string(),
            )
        } else {
            (
                format!("numeric suffix `{}` is deprecated", kind),
                format!(
                    "write `1 as {}` or a typed binding; numeric suffixes are removed in the next minor release",
                    if kind == "i32" { "Int32" } else { "Int64" }
                ),
            )
        };
        self.warns
            .push(Diagnostic::warning("W1006", sp, msg).with_help(help));
    }

    /// Error recovery: skip to next likely item boundary.
    fn recover(&mut self) {
        let mut depth = 0;
        loop {
            match self.cur() {
                Tok::Eof => return,
                Tok::LBrace => {
                    depth += 1;
                    self.bump();
                }
                Tok::RBrace => {
                    if depth == 0 {
                        return;
                    }
                    depth -= 1;
                    self.bump();
                }
                Tok::Fun if depth == 0 => return,
                Tok::Nl | Tok::Semi if depth == 0 => {
                    self.bump();
                    // after a separator at depth 0, if next is `fun` or EOF we're synced;
                    // otherwise keep skipping one more token? Return and let parse_item decide.
                    if matches!(self.cur(), Tok::Fun | Tok::Eof) {
                        return;
                    }
                    // If next looks like start of fun (`pub`), sync too.
                    if matches!(self.cur(), Tok::Pub) {
                        return;
                    }
                    return;
                }
                _ => {
                    self.bump();
                }
            }
        }
    }
}

enum ParsedStmt {
    Stmt(Stmt),
    Bare(Expr, Span),
}

fn describe(t: &Tok) -> String {
    match t {
        Tok::Eof => "end of file".into(),
        Tok::Nl => "newline".into(),
        Tok::Ident(n) => format!("identifier `{}`", n),
        Tok::IntLit(_) => "integer literal".into(),
        Tok::FloatLit(_) => "float literal".into(),
        Tok::StrLit(_) => "string literal".into(),
        Tok::CharLit(_) => "character literal".into(),
        other => format!("`{:?}`", other),
    }
}
