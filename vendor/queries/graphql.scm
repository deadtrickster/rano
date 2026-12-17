; GraphQL highlights for `tree-sitter-graphql` 0.3 (joowani/tree-sitter-graphql).
; That crate ships no `queries/` directory at all, so this is written against
; its `src/node-types.json` rather than copied: every node named here is one
; the grammar has, and the anonymous literals are spelled as the grammar does.

(comment) @comment

(string_value) @string

[
  (int_value)
  (float_value)
] @number

[
  (boolean_value)
  (null_value)
] @constant

(variable) @variable.builtin

; The type keywords of the SDL and the fragment/inline directives.
[
  "schema"
  "scalar"
  "type"
  "interface"
  "union"
  "enum"
  "input"
  "directive"
  "extend"
  "implements"
  "repeatable"
  "fragment"
  "on"
] @keyword

(operation_type) @keyword

; Directive locations (`@link`'s argument list): SCHEMA, OBJECT, FIELD, …
[
  (executable_directive_location)
  (type_system_directive_location)
] @keyword

; A type's name where it is defined; a reference is `(named_type) @type`.
[
  (object_type_definition (name) @type)
  (interface_type_definition (name) @type)
  (union_type_definition (name) @type)
  (enum_type_definition (name) @type)
  (input_object_type_definition (name) @type)
  (scalar_type_definition (name) @type)
  (object_type_extension (name) @type)
  (interface_type_extension (name) @type)
  (union_type_extension (name) @type)
  (enum_type_extension (name) @type)
  (input_object_type_extension (name) @type)
  (scalar_type_extension (name) @type)
]

(named_type) @type

(directive (name) @function)

(fragment_name) @function

; The names a query selects and passes, not the selection sets around them.
(field (name) @property)

(argument (name) @property)

(object_field (name) @property)

(field_definition (name) @function)

(input_value_definition (name) @property)
