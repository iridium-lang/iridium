; Iridium syntax highlighting (Lua-based grammar + Iridium extensions)

; Comments
(comment) @comment

; Strings
(string) @string

; Numbers
(number) @number

; Constants & booleans
[
  (true)
  (false)
] @boolean

(nil) @constant.builtin

; Self
((identifier) @variable.special
  (#eq? @variable.special "self"))

; Keywords
[
  "local"
  "function"
  "if"
  "then"
  "elseif"
  "else"
  "for"
  "in"
  "do"
  "while"
  "repeat"
  "until"
  "break"
  "return"
  "end"
  "and"
  "or"
  "not"
] @keyword

; Iridium-specific contextual keywords
((identifier) @keyword
  (#any-of? @keyword "continue" "type" "match" "with" "case" "is" "try" "fail"))

; Iridium primitive types
((identifier) @type.builtin
  (#any-of? @type.builtin "int" "float" "bool" "string" "number" "void" "any"))

; Built-in functions
((identifier) @function.builtin
  (#any-of? @function.builtin "print" "tostring" "tonumber" "copy" "type_of" "ipairs" "pairs" "require" "shared"))

; Standard library namespaces
((identifier) @module
  (#any-of? @module "string" "math" "table"))

; Standard library constants
(dot_index_expression
  table: (identifier) @_ns
  field: (identifier) @constant.builtin
  (#eq? @_ns "math")
  (#any-of? @constant.builtin "pi" "e"))

; Function declarations
(function_declaration
  name: (identifier) @function)

(function_declaration
  name: (dot_index_expression
    table: (identifier) @type
    field: (identifier) @function))

(function_declaration
  name: (method_index_expression
    table: (identifier) @type
    method: (identifier) @function.method))

; Parameters
(parameters
  name: (identifier) @variable.parameter)

; Function & method calls
(function_call
  name: (identifier) @function.call)

(function_call
  name: (dot_index_expression
    field: (identifier) @function.call))

(function_call
  name: (method_index_expression
    method: (identifier) @function.method))

; Field access & table fields
(dot_index_expression
  field: (identifier) @property)

(field
  name: (identifier) @property)

; Operators
[
  "+"
  "-"
  "*"
  "/"
  "//"
  "%"
  "^"
  "#"
  "=="
  "~="
  "<="
  ">="
  "<"
  ">"
  "="
  ".."
] @operator

; Punctuation
[
  "("
  ")"
  "["
  "]"
  "{"
  "}"
] @punctuation.bracket

[
  ","
  ";"
  ":"
  "."
] @punctuation.delimiter
