# Vendored: tree-sitter-aql

The C source of the [AQL grammar][upstream] for tree-sitter, copied from
`deadtrickster/tree-sitter-aql` at `2a6ecf5` (`src/parser.c`,
`src/tree_sitter/*.h`, `queries/highlights.scm`), MIT OR Apache-2.0,
© Francisco Serrano Baptista.

That fork is `FranciscoSerranoBaptista/tree-sitter-aql` with its `grammar.js`
aligned against ArangoDB's own `arangod/Aql/Parser/grammar.y` (its upstream was
modelled on another engine's AQL). The generated parser is ABI 15, which the
0.27 runtime rano uses loads; `src/syntax.rs` declares the `tree_sitter_aql`
symbol directly and `build.rs` compiles this file into rano.

Vendored rather than depended on because the crate is not on crates.io and
`deny.toml` admits no git source.

[upstream]: https://github.com/deadtrickster/tree-sitter-aql
