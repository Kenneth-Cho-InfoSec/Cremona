/**
 * Lightweight Cremona grammar for editor highlighting.
 *
 * This is deliberately a token-level grammar: it recognize the lexer's
 * keywords, literals, comments, operators and contextual headers rather than
 * reproducing the compiler's full parser. That keeps Tree-sitter queries
 * simple and robust while still following crates/cremona_core/src/token.rs.
 */
module.exports = grammar({
  name: 'cremona',

  extras: $ => [/\s/, $.line_comment, $.block_comment],

  rules: {
    source_file: $ => repeat($._item),

    _item: $ => choice(
      $.shebang,
      $.attribute,
      $.header,
      $.foreign_block,
      $.function_declaration,
      $.type_declaration,
      $.keyword_control,
      $.keyword_declaration,
      $.keyword_import,
      $.keyword_reserved,
      $.storage_modifier,
      $.builtin_type,
      $.constant,
      $.builtin_function,
      $.string,
      $.triple_string,
      $.interpolation,
      $.char_literal,
      $.lifetime,
      $.number,
      $.raw_identifier,
      $.unit,
      $.identifier,
      $.operator,
    ),

    shebang: $ => token(/#[!][^\r\n]*/),

    line_comment: $ => token(/\/\/[^\r\n]*/),

    // Cremona block comments nest.
    block_comment: $ => seq(
      '/*',
      repeat(choice($.block_comment, /[^*\/]+/, /\*+[^\/*]/, /\/+[^*\/]/)),
      '*/',
    ),

    _bracket_open: $ => token('['),

    _bracket_close: $ => token(']'),

    attribute: $ => seq($._bracket_open, 'cfg', '(', repeat($._item), ')', $._bracket_close),

    // Contextual words are only highlighted in the places where the parser
    // gives them special meaning. Elsewhere they remain ordinary identifiers.
    header: $ => choice(
      seq('mode', choice('imp', 'exp'), ';'),
      seq('prelude', ';'),
      seq('module', $.identifier, repeat(seq(choice('::', '.'), $.identifier)), ';'),
      seq(
        'import',
        optional(choice('pub', 'public', 'private')),
        repeat(choice(
          $.identifier,
          $.keyword_import,
          '::', '.', '{', '}', ',', '*',
        )),
        ';',
      ),
    ),

    foreign_block: $ => seq(
      'unsafe',
      choice(
        seq('asm', '(', repeat($._item), ')'),
        seq(choice('rust', 'kotlin'), $.foreign_body),
      ),
    ),

    foreign_body: $ => seq(
      '{',
      repeat(choice($.foreign_body, /[^{}\r\n]+/)),
      '}',
    ),

    function_declaration: $ => seq('fun', field('name', $.identifier)),

    type_declaration: $ => seq(
      choice('struct', 'enum', 'trait', 'impl'),
      field('name', $.identifier),
    ),

    keyword_control: $ => choice(
      'if', 'else', 'unless', 'until', 'while', 'for', 'loop',
      'break', 'continue', 'return', 'match', 'defer', 'when',
    ),

    keyword_declaration: $ => choice('val', 'var', 'let'),

    keyword_import: $ => choice('as', 'in', 'use'),

    keyword_reserved: $ => choice(
      'type', 'const', 'static', 'dyn', 'move', 'mut', 'ref',
      'self', 'Self',
    ),

    storage_modifier: $ => choice('pub', 'public', 'private', 'unsafe', 'extern'),

    builtin_type: $ => choice(
      'Int32', 'Int64', 'Float64', 'Bool', 'String', 'Unit',
      'Option', 'Result', 'Vec', 'Array', 'ArrayD', 'Mat', 'Factor',
      'StringIndex',
    ),

    constant: $ => choice('true', 'false', 'Some', 'None', 'Ok', 'Err'),

    builtin_function: $ => choice('println', 'print', 'vec'),

    string: $ => seq(
      '"',
      repeat(choice($.string_escape, $.interpolation, /[^"\\\r\n$]+/, '$')),
      '"',
    ),

    // Triple-quoted strings opt out of interpolation; only \\\"\"\" is special.
    triple_string: $ => seq(
      '"""',
      repeat(choice($.triple_string_escape, /[^"\\]+/, '"', '\\')),
      '"""',
    ),

    string_escape: $ => token(choice(/\\"""/, /\\[\s\S]/)),

    triple_string_escape: $ => token(/\\"""/),

    interpolation: $ => choice(
      seq('$', $.identifier),
      seq('${', repeat($._item), '}'),
    ),

    char_literal: $ => seq(
      "'",
      token(/\\(?:u\{[0-9A-Fa-f_]+\}|x[0-9A-Fa-f]{2}|.)|[^'\\\r\n]/),
      "'",
    ),

    lifetime: $ => token(/'[A-Za-z_][A-Za-z0-9_]*/),

    number: $ => token(/0[xX][0-9a-fA-F_]+(?:i32|i64|f64)?|0[oO][0-7_]+(?:i32|i64|f64)?|0[bB][01_]+(?:i32|i64|f64)?|[0-9][0-9_]*(?:\.[0-9][0-9_]*)?(?:[eE][+-]?[0-9]+)?(?:i32|i64|f64)?/),

    raw_identifier: $ => token(/r#[A-Za-z_][A-Za-z0-9_]*/),

    unit: $ => token(/@[A-Za-z_][A-Za-z0-9_\/*^()-]*/),

    identifier: $ => token(/[A-Za-z_][A-Za-z0-9_]*/),

    operator: $ => choice(
      prec(1, token(choice(
        '|>', '??', '?.', '::', '..=', '..', '&&', '||', '==', '!=',
        '<=', '>=', '->', '+=', '-=', '*=', '/=', '%=',
        '+', '-', '*', '/', '%', '<', '>', '=', '!', '&', '|',
        '?', '@', '^', '.', ':', ',', ';', '(', ')', '{', '}',
      ))),
      $._bracket_open,
      $._bracket_close,
    ),
  },
});
