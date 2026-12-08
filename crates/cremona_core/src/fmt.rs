use crate::lexer;
use crate::source::Source;
use crate::token::{Tok, Token};

/// Rewrite Cremona source to the primary descriptive Swift-inspired syntax
/// (removing symbolic `*` / `&` pointer/reference syntax, `fun`, `&&`/`||`/`!`,
/// and `..`/`..=` where appropriate), then normalize whitespace.
pub fn format_source(src: &str) -> String {
    let source = Source::new("<fmt>".to_string(), src.to_string());
    let (toks, errs) = lexer::lex(&source);
    if !errs.is_empty() {
        return normalize_whitespace(src);
    }

    let mut edits: Vec<(usize, usize, String)> = vec![];
    let mut i = 0;
    while i < toks.len() {
        let tok = &toks[i];
        match &tok.kind {
            Tok::Fun => {
                if &src[tok.span.start..tok.span.end] == "fun" {
                    edits.push((tok.span.start, tok.span.end, "func".to_string()));
                }
                i += 1;
            }
            Tok::RParen => {
                // Return type `: T` after `)` in a `fun`/`func` signature -> ` -> T`
                if matches!(toks.get(i + 1).map(|t| &t.kind), Some(Tok::Colon))
                    && is_fn_header(&toks, i)
                {
                    let c = &toks[i + 1];
                    let has_space_before = c.span.start > tok.span.end;
                    let rep = if has_space_before { "->" } else { " ->" };
                    edits.push((c.span.start, c.span.end, rep.to_string()));
                }
                i += 1;
            }
            Tok::AndAnd => {
                edits.push((tok.span.start, tok.span.end, "and".to_string()));
                i += 1;
            }
            Tok::OrOr => {
                edits.push((tok.span.start, tok.span.end, "or".to_string()));
                i += 1;
            }
            Tok::Bang => {
                let rep = if src.as_bytes().get(tok.span.end) == Some(&b' ') {
                    "not"
                } else {
                    "not "
                };
                edits.push((tok.span.start, tok.span.end, rep.to_string()));
                i += 1;
            }
            Tok::DotDot => {
                if &src[tok.span.start..tok.span.end] == ".." {
                    edits.push((tok.span.start, tok.span.end, "..<".to_string()));
                }
                i += 1;
            }
            Tok::DotDotEq => {
                if &src[tok.span.start..tok.span.end] == "..=" {
                    edits.push((tok.span.start, tok.span.end, "...".to_string()));
                }
                i += 1;
            }
            Tok::Star if is_type_prefix(&toks, i) => {
                if let Some((ty_end, ty_text)) = span_type_after(&toks, i + 1, src) {
                    edits.push((tok.span.start, ty_end, format!("Pointer<{}>", ty_text)));
                    i = advance_past(&toks, i + 1, ty_end);
                    continue;
                }
                i += 1;
            }
            Tok::Amp | Tok::AmpMut if is_type_prefix(&toks, i) => {
                let mut is_mut = matches!(tok.kind, Tok::AmpMut);
                let mut t_idx = i + 1;
                if !is_mut && matches!(toks.get(t_idx).map(|t| &t.kind), Some(Tok::Mut)) {
                    is_mut = true;
                    t_idx += 1;
                }
                if let Some((ty_end, ty_text)) = span_type_after(&toks, t_idx, src) {
                    let wrapper = if is_mut {
                        "MutableReference"
                    } else {
                        "Reference"
                    };
                    edits.push((tok.span.start, ty_end, format!("{}<{}>", wrapper, ty_text)));
                    i = advance_past(&toks, t_idx, ty_end);
                    continue;
                }
                i += 1;
            }
            Tok::Star if is_unary_prefix(&toks, i) => {
                if let Some((end, inner_text)) = span_place_after(&toks, i + 1, src) {
                    edits.push((tok.span.start, end, format!("{}.value", inner_text)));
                    i = advance_past(&toks, i + 1, end);
                    continue;
                }
                i += 1;
            }
            Tok::Amp | Tok::AmpMut => {
                let mut is_mut = matches!(tok.kind, Tok::AmpMut);
                let mut e_idx = i + 1;
                if !is_mut && matches!(toks.get(e_idx).map(|t| &t.kind), Some(Tok::Mut)) {
                    is_mut = true;
                    e_idx += 1;
                }
                if let Some((end, inner_text)) = span_place_after(&toks, e_idx, src) {
                    let is_ptr_decl = !is_mut && decl_preceded_by_pointer(&toks, i);
                    let rep = if is_mut {
                        format!("borrow_mut({})", inner_text)
                    } else if is_ptr_decl {
                        format!("address(of: {})", inner_text)
                    } else {
                        format!("borrow({})", inner_text)
                    };
                    edits.push((tok.span.start, end, rep));
                    i = advance_past(&toks, e_idx, end);
                    continue;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }

    let mut result = src.to_string();
    edits.sort_by(|a, b| b.0.cmp(&a.0));
    let mut last_start = usize::MAX;
    for (s, e, rep) in edits {
        if e <= last_start && e <= result.len() {
            result.replace_range(s..e, &rep);
            last_start = s;
        }
    }
    normalize_whitespace(&result)
}

fn normalize_whitespace(src: &str) -> String {
    let mut out = String::new();
    for line in src.lines() {
        out.push_str(line.trim_end().replace('\t', "    ").as_str());
        out.push('\n');
    }
    out
}

fn prev_sig(toks: &[Token], mut i: usize) -> Option<&Token> {
    while i > 0 {
        i -= 1;
        if !matches!(toks[i].kind, Tok::Nl) {
            return Some(&toks[i]);
        }
    }
    None
}

fn is_fn_header(toks: &[Token], rparen_idx: usize) -> bool {
    let mut depth = 0usize;
    let mut j = rparen_idx;
    loop {
        match toks[j].kind {
            Tok::RParen => depth += 1,
            Tok::LParen => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    // Check preceding `Ident` then `Tok::Fun`
                    if let Some(prev) = prev_sig(toks, j) {
                        if matches!(prev.kind, Tok::Ident(_)) {
                            let ident_pos = toks
                                .iter()
                                .position(|t| t.span.start == prev.span.start)
                                .unwrap_or(0);
                            if let Some(kw) = prev_sig(toks, ident_pos) {
                                return matches!(kw.kind, Tok::Fun);
                            }
                        }
                    }
                    return false;
                }
            }
            _ => {}
        }
        if j == 0 {
            break;
        }
        j -= 1;
    }
    false
}

fn is_type_prefix(toks: &[Token], idx: usize) -> bool {
    let Some(prev) = prev_sig(toks, idx) else {
        return false;
    };
    if matches!(prev.kind, Tok::Colon | Tok::Arrow | Tok::Lt) {
        return true;
    }
    if matches!(prev.kind, Tok::Comma) {
        // Distinguish generic/param list commas from call argument commas:
        // scan back to matching `(`, `[`, or `<`.
        let mut depth_paren = 0usize;
        let mut depth_angle = 0usize;
        let mut j = idx;
        while j > 0 {
            j -= 1;
            match toks[j].kind {
                Tok::RParen => depth_paren += 1,
                Tok::LParen => {
                    if depth_paren == 0 {
                        return is_fn_header(toks, find_matching_rparen(toks, j).unwrap_or(j));
                    }
                    depth_paren -= 1;
                }
                Tok::Gt => depth_angle += 1,
                Tok::Lt => {
                    if depth_angle == 0 {
                        return true;
                    }
                    depth_angle -= 1;
                }
                _ => {}
            }
        }
    }
    false
}

fn find_matching_rparen(toks: &[Token], lparen_idx: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (k, t) in toks.iter().enumerate().skip(lparen_idx) {
        match t.kind {
            Tok::LParen => depth += 1,
            Tok::RParen => {
                depth -= 1;
                if depth == 0 {
                    return Some(k);
                }
            }
            _ => {}
        }
    }
    None
}

fn is_unary_prefix(toks: &[Token], idx: usize) -> bool {
    if idx == 0 || matches!(toks[idx - 1].kind, Tok::Nl) {
        return true;
    }
    let Some(prev) = prev_sig(toks, idx) else {
        return true;
    };
    !matches!(
        prev.kind,
        Tok::Ident(_)
            | Tok::IntLit(_)
            | Tok::FloatLit(_)
            | Tok::StrLit(_)
            | Tok::RParen
            | Tok::RBracket
            | Tok::Self_
    )
}

fn decl_preceded_by_pointer(toks: &[Token], eq_rhs_idx: usize) -> bool {
    // Check if the nearest `=` before `eq_rhs_idx` has `Pointer<` or `*` in its annotation.
    let Some(eq) = prev_sig(toks, eq_rhs_idx) else {
        return false;
    };
    if !matches!(eq.kind, Tok::Eq) {
        return false;
    }
    let eq_pos = toks
        .iter()
        .position(|t| t.span.start == eq.span.start)
        .unwrap_or(0);
    let mut j = eq_pos;
    while j > 0 {
        j -= 1;
        match &toks[j].kind {
            Tok::Var | Tok::Semi | Tok::Nl | Tok::LBrace => break,
            Tok::Ident(n) if n == "Pointer" => return true,
            Tok::Star => return true,
            _ => {}
        }
    }
    false
}

fn span_type_after(toks: &[Token], start_idx: usize, src: &str) -> Option<(usize, String)> {
    let t = toks.get(start_idx)?;
    if let Tok::Ident(_) = &t.kind {
        let mut end = t.span.end;
        let mut k = start_idx + 1;
        if matches!(toks.get(k).map(|x| &x.kind), Some(Tok::Lt)) {
            let mut depth = 0usize;
            while k < toks.len() {
                match toks[k].kind {
                    Tok::Lt => depth += 1,
                    Tok::Gt => {
                        depth -= 1;
                        end = toks[k].span.end;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                k += 1;
            }
        }
        return Some((end, src[t.span.start..end].to_string()));
    }
    None
}

fn span_place_after(toks: &[Token], start_idx: usize, src: &str) -> Option<(usize, String)> {
    let t = toks.get(start_idx)?;
    if matches!(t.kind, Tok::Ident(_) | Tok::Self_) {
        let mut end = t.span.end;
        let mut k = start_idx + 1;
        while k < toks.len() {
            match &toks[k].kind {
                Tok::Dot if matches!(toks.get(k + 1).map(|x| &x.kind), Some(Tok::Ident(_))) => {
                    end = toks[k + 1].span.end;
                    k += 2;
                }
                _ => break,
            }
        }
        return Some((end, src[t.span.start..end].to_string()));
    }
    None
}

fn advance_past(toks: &[Token], mut idx: usize, end_byte: usize) -> usize {
    while idx < toks.len() && toks[idx].span.end <= end_byte {
        idx += 1;
    }
    idx
}

#[cfg(test)]
mod tests {
    use super::format_source;

    #[test]
    fn formatter_prefers_descriptive_non_symbolic_syntax() {
        let input = "fun inc(x: &mut Int32, y: &Int32): *Int32 {\n    var p: *Int32 = &y\n    var r: &Int32 = &y\n    var m: &mut Int32 = &mut x\n    var v = *p\n    *p = 20\n    var prod = 3 * 4\n    if (a && !b) || c {\n        for (i in 0..10) { }\n    }\n}\n";
        let out = format_source(input);
        assert!(out.contains("func inc(x: MutableReference<Int32>, y: Reference<Int32>) -> Pointer<Int32>"), "{}", out);
        assert!(out.contains("var p: Pointer<Int32> = address(of: y)"), "{}", out);
        assert!(out.contains("var r: Reference<Int32> = borrow(y)"), "{}", out);
        assert!(out.contains("var m: MutableReference<Int32> = borrow_mut(x)"), "{}", out);
        assert!(out.contains("var v = p.value"), "{}", out);
        assert!(out.contains("p.value = 20"), "{}", out);
        assert!(out.contains("var prod = 3 * 4"), "{}", out);
        assert!(out.contains("a and not b"), "{}", out);
        assert!(out.contains("0..<10"), "{}", out);
    }
}
