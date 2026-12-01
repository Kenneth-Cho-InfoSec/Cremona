; Trivia and headers
(shebang) @comment
(line_comment) @comment
(block_comment) @comment

(attribute) @attribute
(attribute (identifier) @constant)

(header ["mode" "prelude" "module" "import" "pub" "public" "private"] @keyword)
(header (keyword_import) @keyword)
(header ["imp" "exp"] @constant.builtin)

(function_declaration "fun" @keyword)
(function_declaration name: (identifier) @function)
(type_declaration ["struct" "enum" "trait" "impl"] @keyword)
(type_declaration name: (identifier) @type)

(foreign_block ["unsafe" "asm" "rust" "kotlin"] @keyword)
(foreign_body) @embedded

; Lexer keywords
(keyword_control) @keyword
(keyword_declaration) @keyword
(keyword_import) @keyword
(keyword_reserved) @keyword
(storage_modifier) @keyword

; Names and literals
(builtin_type) @type.builtin
(constant) @constant.builtin
(builtin_function) @function @constant.builtin
(string) @string
(triple_string) @string
(string_escape) @string.escape
(triple_string_escape) @string.escape
(interpolation "$" @variable.special)
(interpolation "${" @punctuation.special)
(interpolation) @variable.special
(char_literal) @string.special
(lifetime) @variable.special
(number) @number
(raw_identifier) @variable.special
(unit) @constant
(identifier) @variable
(operator) @operator
