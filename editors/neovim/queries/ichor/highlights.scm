; Comments
(line_comment) @comment
(block_comment) @comment

; Keywords
[
  "fn"
  "struct"
  "import"
  "let"
  "mut"
  "if"
  "else"
  "while"
  "return"
  "break"
  "continue"
  "as"
] @keyword

; Types
(primitive_type) @type.builtin
(box_type "Box" @type.builtin)
(type_identifier) @type
(struct_definition name: (identifier) @type)
(struct_literal name: (identifier) @type)

; Functions
(function_definition name: (identifier) @function)
(call_expression function: (identifier) @function.call)

; Fields & Parameters
(field_definition name: (identifier) @property)
(field_initializer name: (identifier) @property)
(field_expression field: (identifier) @property)
(parameter name: (identifier) @variable.parameter)
(let_statement name: (identifier) @variable)

; Modules
(module_path (identifier) @module)

; Literals
(boolean_literal) @boolean
(integer_literal) @number
(float_literal) @number.float

; Operators
[
  "+"
  "-"
  "*"
  "/"
  "%"
  "="
  "+="
  "-="
  "*="
  "/="
  "=="
  "!="
  "<"
  "<="
  ">"
  ">="
  "!"
  "&"
  "&&"
  "|"
  "||"
  "^"
  "<<"
  ">>"
  "->"
] @operator

; Punctuation
["(" ")" "{" "}" "[" "]"] @punctuation.bracket
["," ":" "::" ";" "."] @punctuation.delimiter
