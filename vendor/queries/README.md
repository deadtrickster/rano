# Vendored highlight queries

The two crates in rano's syntax table that ship a grammar without exporting a
usable `HIGHLIGHTS_QUERY` const. Both are read with `include_str!` from
`src/syntax.rs`.

## `julia.scm`

Copied verbatim from `tree-sitter-julia` 0.23.1, `queries/highlights.scm`
(the crate ships the file but exports only `LANGUAGE`), MIT, © the
tree-sitter-julia contributors. The crate declares no per-file header; the
licence is the crate's `Cargo.toml` `license = "MIT"`.

## `graphql.scm`

Written for this tree against `tree-sitter-graphql` 0.3.0's
`src/node-types.json` and `grammar.js`: that crate ships no `queries/`
directory at all, so there was nothing to copy. MIT, like the grammar.
