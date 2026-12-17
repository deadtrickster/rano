# Vendored highlight queries

`tree-sitter-kotlin-ng` and `tree-sitter-hcl` ship no highlighting query, so their
`highlights.scm` files come from
[nvim-treesitter](https://github.com/nvim-treesitter/nvim-treesitter) at
`194492ac65136f5ad94e1815624cc8c2c59851c1`, Apache-2.0:

- `hcl.scm` — `queries/hcl/highlights.scm`, verbatim.
- `kotlin.scm` — adapted from `queries/kotlin/highlights.scm`. The upstream file names
  nodes (`simple_identifier`, `type_identifier`, `navigation_suffix`, `import_header`,
  …) that `tree-sitter-kotlin-ng` 1.1.0 does not have, so it did not compile; it was
  trimmed to this grammar's node names, `#lua-match?` became `#match?`, and the
  multiline-comment and regex-helper patterns were dropped.

`src/syntax.rs` reads them with `include_str!`; the grammars themselves come from
the crates.
