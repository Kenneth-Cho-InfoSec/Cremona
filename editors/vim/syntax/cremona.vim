" Vim syntax file for the Cremona language
" Language:  Cremona (.cremona, .vv, .vvt)
" Maintainer: Kenneth Cho
" Derived from crates/cremona_core/src/{token,lexer,parser}.rs
" Install:   copy to ~/.vim/syntax/cremona.vim
"            (Neovim: ~/.config/nvim/syntax/cremona.vim)

if exists("b:current_syntax")
  finish
endif

syn case match

" ----- Comments ----------------------------------------------------------
" Block comments nest in the Cremona lexer, so allow self-containment.
syn region cremonaComment start="/\*" end="\*/" contains=cremonaComment,@cremonaTodo
syn match  cremonaComment "//.*$" contains=@cremonaTodo
syn cluster cremonaTodo contains=cremonaTodo
syn keyword cremonaTodo contained TODO FIXME XXX NOTE

" ----- Strings, escapes, interpolation -----------------------------------
" Triple-quoted strings are raw; normal strings use \" escapes.
syn region cremonaString start='"""' skip='\\"""' end='"""'
      \ contains=cremonaInterp,cremonaEscape
syn region cremonaString start='"' skip='\\.' end='"'
      \ contains=cremonaInterp,cremonaEscape
syn match  cremonaEscape contained '\\.'
syn match  cremonaInterp contained "\$[A-Za-z_][A-Za-z0-9_]*"
syn region cremonaInterp contained start="\${" end="}"

" ----- Characters and lifetimes ------------------------------------------
" Defined before lifetimes so 'a' wins over the 'a lifetime prefix.
syn match cremonaChar "'\(\\.\|[^'\\]\)'"
syn match cremonaLifetime "'[A-Za-z_][A-Za-z0-9_]*"

" ----- Attributes: [cfg(feature = "name")] / [cfg(arch = "name")] --------
syn region cremonaAttr start="\[\s*cfg(" end=")\s*\]"
      \ contains=cremonaString,cremonaAttrKey
syn keyword cremonaAttrKey contained cfg feature arch

" ----- Literals ----------------------------------------------------------
syn match cremonaNumber
      \ "\<\(0[xX]\x\+\|0[oO][0-7]\+\|0[bB][01]\+\|\d[\d_]*\(\.\d[\d_]*\)\?\([eE][+-]\?\d\+\)\?\)\(i32\|i64\|f64\)\?\>"
syn keyword cremonaBoolean true false
syn keyword cremonaConstant Some None Ok Err

" ----- Header lines (contextual keywords) --------------------------------
syn match cremonaHeader
      \ "^\s*\(prelude\s*;\|\<mode\s\+\(imp\|exp\)\s*;\|\<module\s\+[A-Za-z_][A-Za-z0-9_.]*\s*;\)"
      \ contains=cremonaHeaderWord
syn keyword cremonaHeaderWord contained mode prelude imp exp module

" ----- Items, statements, types ------------------------------------------
syn match  cremonaFunction "\<fun\s\+\zs[A-Za-z_][A-Za-z0-9_]*"
syn match  cremonaForeign '\<unsafe\s\+\zs\(asm\|rust\|kotlin\)\>'
syn match  cremonaRawIdent '\<r#[A-Za-z_][A-Za-z0-9_]*'
syn keyword cremonaKeyword fun val var return break continue
syn keyword cremonaConditional if else unless until match when
syn keyword cremonaRepeat for while loop in
syn keyword cremonaStorage pub public private mut ref unsafe extern
syn keyword cremonaReserved trait impl type const static dyn move defer use where self Self
syn keyword cremonaType Int32 Int64 Float64 Bool String Unit Option Result Vec Mat Factor StringIndex ArrayD Array
syn match  cremonaBuiltin "\<\(println\|print\|vec\)\>"

" ----- Units of measure: Float64 @m/s^2, expr as @km/h --------------------
syn match cremonaUnit "@[A-Za-z_][A-Za-z0-9_/*^()-]*"

" ----- Operators and punctuation -----------------------------------------
syn match cremonaOperator '??\|?\.\|::\|\.\.=\|\.\.\|&&\|||==\|!=\|<=\|>=\|->\||>\|+=\|-=\|\*=\|/=\|%=\|[+*/%<>=!&|?@^]'

" ----- Highlight links (standard groups so colorschemes work) ------------
hi def link cremonaComment     Comment
hi def link cremonaTodo        Todo
hi def link cremonaString      String
hi def link cremonaEscape      Special
hi def link cremonaInterp      PreProc
hi def link cremonaChar        Character
hi def link cremonaLifetime    Identifier
hi def link cremonaAttr        PreProc
hi def link cremonaAttrKey     Keyword
hi def link cremonaNumber      Number
hi def link cremonaBoolean     Boolean
hi def link cremonaConstant    Constant
hi def link cremonaHeader      Statement
hi def link cremonaHeaderWord  Keyword
hi def link cremonaFunction    Function
hi def link cremonaForeign     Keyword
hi def link cremonaRawIdent    Identifier
hi def link cremonaKeyword     Statement
hi def link cremonaConditional Conditional
hi def link cremonaRepeat      Repeat
hi def link cremonaStorage     StorageClass
hi def link cremonaReserved    Keyword
hi def link cremonaType        Type
hi def link cremonaBuiltin     Function
hi def link cremonaUnit        PreProc
hi def link cremonaOperator    Operator

let b:current_syntax = "cremona"
