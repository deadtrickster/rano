; Adapted from nvim-treesitter's kotlin highlights (Apache-2.0, see README.md).
; Its node names (simple_identifier, type_identifier, navigation_suffix,
; import_header, ...) do not exist in tree-sitter-kotlin-ng 1.1.0, so the
; patterns were trimmed to the nodes this grammar has; nvim-only `#lua-match?`
; became `#match?`, and the multiline-comment/regex-helper patterns dropped.

; Identifiers
(identifier) @variable

; `it` keyword inside lambdas
((identifier) @variable.builtin
  (#eq? @variable.builtin "it"))

; `field` keyword inside property getter/setter
((identifier) @variable.builtin
  (#eq? @variable.builtin "field"))

[
  "this"
  "super"
  "this@"
  "super@"
] @variable.builtin

(this_expression) @variable.builtin
(super_expression) @variable.builtin

(class_parameter
  (identifier) @variable.member)

; id_1.id_2: the trailing identifier of a navigation expression
(navigation_expression
  .
  (identifier)
  (identifier) @variable.member)

; SCREAMING CASE identifiers are assumed to be constants
((identifier) @constant
  (#match? @constant "^[A-Z][A-Z0-9_]*$"))

(enum_entry
  (identifier) @constant)

(user_type
  (identifier) @type)

(type_alias
  type: (identifier) @type.definition)

((user_type
  (identifier) @type.builtin)
  (#any-of? @type.builtin
    "Byte" "Short" "Int" "Long" "UByte" "UShort" "UInt" "ULong" "Float" "Double" "Boolean" "Char"
    "String" "Array" "ByteArray" "ShortArray" "IntArray" "LongArray" "UByteArray" "UShortArray"
    "UIntArray" "ULongArray" "FloatArray" "DoubleArray" "BooleanArray" "CharArray" "Map" "Set"
    "List" "EmptyMap" "EmptySet" "EmptyList" "MutableMap" "MutableSet" "MutableList"))

(package_header
  "package" @keyword)

(package_header
  (qualified_identifier
    (identifier) @module))

(import
  "import" @keyword.import)

(label) @label

; Function definitions
(function_declaration
  name: (identifier) @function)

(getter
  "get" @function.builtin)

(setter
  "set" @function.builtin)

(primary_constructor) @constructor

(secondary_constructor
  "constructor" @constructor)

(constructor_invocation
  (user_type
    (identifier) @constructor))

(anonymous_initializer
  "init" @constructor)

(parameter
  (identifier) @variable.parameter)

; lambda parameters
(lambda_literal
  (lambda_parameters
    (variable_declaration
      (identifier) @variable.parameter)))

; Function calls
; function()
(call_expression
  .
  (identifier) @function.call)

; ::function
(callable_reference
  .
  (identifier) @function.call)

; object.function()
(call_expression
  (navigation_expression
    .
    (identifier)
    (identifier) @function.call))

(call_expression
  .
  (identifier) @function.builtin
  (#any-of? @function.builtin
    "arrayOf" "arrayOfNulls" "byteArrayOf" "shortArrayOf" "intArrayOf" "longArrayOf" "ubyteArrayOf"
    "ushortArrayOf" "uintArrayOf" "ulongArrayOf" "floatArrayOf" "doubleArrayOf" "booleanArrayOf"
    "charArrayOf" "emptyArray" "mapOf" "setOf" "listOf" "emptyMap" "emptySet" "emptyList"
    "mutableMapOf" "mutableSetOf" "mutableListOf" "print" "println" "error" "TODO" "run"
    "runCatching" "repeat" "lazy" "lazyOf" "enumValues" "enumValueOf" "assert" "check"
    "checkNotNull" "require" "requireNotNull" "with" "suspend" "synchronized"))

; Literals
[
  (line_comment)
  (block_comment)
] @comment

((block_comment) @comment.documentation
  (#match? @comment.documentation "^/[*][*][^*].*[*]/$"))

(shebang) @keyword.directive

(float_literal) @number.float

(number_literal) @number

(character_literal) @character

(string_literal) @string

(multiline_string_literal) @string

(escape_sequence) @string.escape

; Keywords
(type_alias
  "typealias" @keyword)

(companion_object
  "companion" @keyword)

[
  (class_modifier)
  (member_modifier)
  (function_modifier)
  (property_modifier)
  (platform_modifier)
  (variance_modifier)
  (parameter_modifier)
  (visibility_modifier)
  (reification_modifier)
  (inheritance_modifier)
] @keyword.modifier

[
  "val"
  "var"
  ;	"typeof" ; NOTE: It is reserved for future use
] @keyword

[
  "enum"
  "class"
  "object"
  "interface"
] @keyword.type

[
  "return"
  "return@"
] @keyword.return

"suspend" @keyword.coroutine

"fun" @keyword.function

[
  "if"
  "else"
  "when"
] @keyword.conditional

[
  "for"
  "do"
  "while"
] @keyword.repeat

[
  "try"
  "catch"
  "throw"
  "finally"
] @keyword.exception

(annotation
  "@" @attribute
  (use_site_target)? @attribute)

(annotation
  (user_type
    (identifier) @attribute))

(annotation
  (constructor_invocation
    (user_type
      (identifier) @attribute)))

(file_annotation
  "@" @attribute
  "file" @attribute
  ":" @attribute)

(file_annotation
  (user_type
    (identifier) @attribute))

(file_annotation
  (constructor_invocation
    (user_type
      (identifier) @attribute)))

; Operators & Punctuation
[
  "!"
  "!="
  "!=="
  "="
  "=="
  "==="
  ">"
  ">="
  "<"
  "<="
  "||"
  "&&"
  "+"
  "++"
  "+="
  "-"
  "--"
  "-="
  "*"
  "*="
  "/"
  "/="
  "%"
  "%="
  "?."
  "?:"
  "!!"
  "is"
  "!is"
  "in"
  "!in"
  "as"
  "as?"
  ".."
  "->"
] @operator

[
  "("
  ")"
  "["
  "]"
  "{"
  "}"
] @punctuation.bracket

[
  "."
  ","
  ";"
  ":"
  "::"
] @punctuation.delimiter

(super_expression
  [
    "<"
    ">"
  ] @punctuation.delimiter)

(type_arguments
  [
    "<"
    ">"
  ] @punctuation.delimiter)

(type_parameters
  [
    "<"
    ">"
  ] @punctuation.delimiter)

; String interpolation
(interpolation
  "$" @punctuation.special
  (identifier) @variable)

(interpolation
  "${" @punctuation.special
  "}" @punctuation.special)
