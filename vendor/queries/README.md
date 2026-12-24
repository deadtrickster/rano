# Vendored highlight queries

Queries for crates in rano's syntax table that ship a grammar without exporting a
usable `HIGHLIGHTS_QUERY` const. `src/syntax.rs` reads them with `include_str!`;
the grammars themselves come from the crates.

## `hcl.scm` and `kotlin.scm`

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

## `julia.scm`

Copied verbatim from `tree-sitter-julia` 0.23.1, `queries/highlights.scm`
(the crate ships the file but exports only `LANGUAGE`), MIT, © the
tree-sitter-julia contributors. The crate declares no per-file header; the
licence is the crate's `Cargo.toml` `license = "MIT"`.

## `graphql.scm`

Written for this tree against `tree-sitter-graphql` 0.3.0's
`src/node-types.json` and `grammar.js`: that crate ships no `queries/`
directory at all, so there was nothing to copy. MIT, like the grammar.

## `openscad.scm`

Copied from `tree-sitter-openscad-ng` 0.7.1, `queries/highlights.scm`
(the crate ships the file; its `HIGHLIGHTS_QUERY` const sits behind
`#[cfg(with_highlights_query)]`, which no declared feature turns on, so the
crate exports no query), MIT, © Ian Boll and Mikhail Katychev.

One line dropped: the file's opening `(identifier) @variable`. In rano a later
capture paints over an earlier one, so it is harmless for an identifier a later
rule reaches — but `special_variable` is a node holding an `identifier` child,
so it repainted the tail of `$fn` plain over the `variable.builtin` the grammar
had just given it. Nothing else is changed; the `@spell` capture is neovim's and
rano leaves it uncoloured.
