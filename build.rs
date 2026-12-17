//! Compiles the vendored tree-sitter grammars (see `vendor/`) into rano.

/// One vendored grammar: its C sources compiled into an archive named for its symbol, then
/// handed to every link.
fn vendored(symbol: &str, dir: &str, files: &[&str]) {
    let mut build = cc::Build::new();
    build
        .include(dir)
        .flag_if_supported("-Wno-unused-parameter")
        .flag_if_supported("-Wno-trigraphs");
    for f in files {
        build.file(f);
        println!("cargo:rerun-if-changed={f}");
    }
    build.compile(symbol);

    // `cargo:rustc-link-lib` from this script reaches the library's own links but not
    // the binary's, so the archive is handed to every link by full path: rustc appends
    // `-C link-arg` after all objects, so resolution does not depend on propagation.
    let out = std::env::var("OUT_DIR").expect("OUT_DIR");
    let lib = if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        format!("{out}/{symbol}.lib")
    } else {
        format!("{out}/lib{symbol}.a")
    };
    println!("cargo:rustc-link-arg={lib}");
}

fn main() {
    vendored(
        "tree_sitter_dockerfile",
        "vendor/tree-sitter-dockerfile",
        &[
            "vendor/tree-sitter-dockerfile/parser.c",
            "vendor/tree-sitter-dockerfile/scanner.c",
        ],
    );
    vendored(
        "tree_sitter_aql",
        "vendor/tree-sitter-aql",
        &["vendor/tree-sitter-aql/parser.c"],
    );
}
