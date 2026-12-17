//! rano's syntax classes for one file, one line per source row: `col:class` pairs
//! for the cells that carry a capture. A dev seam for comparing colouring against
//! another renderer - `scripts/gh-highlight-diff.py` reads it.
//!
//!   cargo run --quiet --example highlight_classes -- <lang token> <path>

use rano::syntax::{Highlighter, Lang};

fn main() {
    let mut args = std::env::args().skip(1);
    let token = args.next().expect("usage: highlight_classes <lang> <file>");
    let path = args.next().expect("usage: highlight_classes <lang> <file>");
    let src = std::fs::read_to_string(&path).expect("read the source");
    let lang = Lang::from_token(&token).unwrap_or_else(|| panic!("no language for {token:?}"));
    let mut hl = Highlighter::new();
    for row in hl.classes(&src, lang) {
        let mut first = true;
        for (col, c) in row.iter().enumerate() {
            if let Some(name) = c {
                if !first {
                    print!(",");
                }
                print!("{col}:{name}");
                first = false;
            }
        }
        println!();
    }
}
