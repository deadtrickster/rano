//! letibot's painter tests, ported. letibot asserted on escape bytes because
//! escape bytes were its output; here the same claims are made about text and
//! roles — "nothing came out bold" is "no span is bold". Where a test's point
//! was the visible text it asserts on the plain text exactly as before.

use super::*;
use crate::markdown::line::{base, spans_width};
use crate::markdown::parse::{IncrementalMarkdown, lex};
use crate::markdown::testing::MARKDOWN;
use crate::style::Attrs;

fn opts() -> RenderOptions {
    RenderOptions::default()
}

fn bounded(limit: usize) -> RenderOptions {
    RenderOptions {
        max_block_lines: limit,
        ..RenderOptions::default()
    }
}

fn text(lines: &[Line]) -> Vec<String> {
    lines.iter().map(Line::plain).collect()
}

fn joined(lines: &[Line]) -> String {
    text(lines).join("\n")
}

fn spans(lines: &[Line]) -> impl Iterator<Item = &Span> {
    lines.iter().flat_map(|l| l.spans.iter())
}

fn has_role(lines: &[Line], r: Role) -> bool {
    spans(lines).any(|s| s.style.top() == r)
}

/// The spans whose text is exactly `t`.
fn span_of<'a>(lines: &'a [Line], t: &str) -> Vec<&'a Span> {
    spans(lines).filter(|s| s.content == t).collect()
}

fn render(src: &str, width: usize) -> Vec<Line> {
    lex(src)
        .iter()
        .flat_map(|b| render_block(b, width, &opts()))
        .collect()
}

/// A tab-indented fence expands its tabs, in every branch. A raw `\t` handed
/// to the terminal is expanded at that terminal's stop while the width layer
/// counts zero columns. Three branches asserted — highlighted, no grammar,
/// and bare — because fixing only the first is the mistake that leaves the
/// others broken.
#[test]
fn a_fenced_block_expands_its_tabs_however_it_is_highlighted() {
    let body: Vec<String> = vec![
        "func f() {".into(),
        "\tif x {".into(),
        "\t\treturn".into(),
        "\t}".into(),
        "}".into(),
    ];
    // go = a grammar rano has; text = one it does not; "" = a bare fence.
    for lang in ["go", "text", ""] {
        let block = Block::Code {
            lang: lang.into(),
            lines: body.clone(),
            closed: true,
        };
        let lines = text(&render_block(&block, 72, &opts()));
        let all = lines.join("\n");
        assert!(
            !all.contains('\t'),
            "a raw tab reached the terminal in a {lang:?} fence: {all:?}"
        );
        // One tab is four columns, two are eight — the run is the case a
        // source-index stop gets wrong, so it is asserted and not assumed.
        assert!(
            lines.iter().any(|l| l.contains("│     if x {")),
            "one tab is four spaces in a {lang:?} fence: {lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("│         return")),
            "two tabs are eight spaces in a {lang:?} fence: {lines:?}"
        );
    }
}

#[test]
fn a_long_block_becomes_a_title_a_count_and_a_tail() {
    let block = Block::Code {
        lang: "rust".into(),
        lines: (0..100).map(|i| format!("line {i}")).collect(),
        closed: true,
    };
    let lines = text(&render_bounded(&block, 72, &bounded(10)));
    assert_eq!(lines.len(), 10);
    assert!(lines[0].contains("rust · 100 lines"), "{:?}", lines[0]);
    assert!(lines[1].contains("lines elided"), "{:?}", lines[1]);
    // The tail is the end, because the end is the interesting part of a
    // streaming block.
    assert!(lines.last().unwrap().contains("└─"));
    assert!(lines[lines.len() - 2].contains("line 99"));
}

#[test]
fn the_bound_is_configurable_not_hardcoded() {
    let block = Block::Code {
        lang: String::new(),
        lines: (0..100).map(|i| format!("line {i}")).collect(),
        closed: true,
    };
    assert_eq!(render_bounded(&block, 72, &bounded(5)).len(), 5);
    assert_eq!(render_bounded(&block, 72, &bounded(30)).len(), 30);
    assert_eq!(render_bounded(&block, 72, &bounded(usize::MAX)).len(), 102);
    // …and unbounded is the default.
    assert_eq!(render_bounded(&block, 72, &opts()).len(), 102);
}

/// The register a reply is drawn in reaches every row, the frozen and the
/// summarised ones included.
#[test]
fn the_register_is_on_every_row() {
    let o = RenderOptions {
        base: Some(Role::Reasoning),
        max_block_lines: 4,
    };
    let lines = render_blocks(&lex(MARKDOWN), 72, &o);
    assert!(lines.iter().all(|l| base(l) == Some(Role::Reasoning)));
}

#[test]
fn wrapping_counts_columns_not_markup() {
    let runs = vec![
        Run {
            text: "a ".into(),
            style: InlineStyle::Plain,
            link: None,
        },
        Run {
            text: "code".into(),
            style: InlineStyle::Code,
            link: None,
        },
        Run {
            text: " b".into(),
            style: InlineStyle::Plain,
            link: None,
        },
    ];
    let s = runs_spans(&runs, Role::Plain);
    assert_eq!(spans_width(&s), "a code b".len());
    let block = Block::Paragraph { lines: vec![runs] };
    assert_eq!(render_block(&block, 20, &opts()).len(), 1);
}

/// A marker in the *hand-written* inline syntax is literal text now: the
/// projection parses `**bold**` into a styled run and the asterisks are gone
/// before the renderer sees them.
#[test]
fn the_renderer_sees_styles_not_markers() {
    let runs = vec![
        Run {
            text: "plain ".into(),
            style: InlineStyle::Plain,
            link: None,
        },
        Run {
            text: "bold".into(),
            style: InlineStyle::Bold,
            link: None,
        },
        Run {
            text: " and ".into(),
            style: InlineStyle::Plain,
            link: None,
        },
        Run {
            text: "code".into(),
            style: InlineStyle::Code,
            link: None,
        },
    ];
    let s = runs_spans(&runs, Role::Plain);
    let l = [Line::new(s)];
    assert_eq!(joined(&l), "plain bold and code");
    assert!(span_of(&l, "bold")[0].style.attrs.contains(Attrs::BOLD));
    assert_eq!(span_of(&l, "code")[0].style.top(), Role::Code);
    assert!(!span_of(&l, "plain ")[0].style.attrs.contains(Attrs::BOLD));
}

#[test]
fn painting_a_code_block_never_changes_the_text_in_it() {
    // The invariant that makes a highlighter safe to put underneath a wrapper:
    // drop the roles and the source comes back.
    let block = Block::Code {
        lang: "rust".into(),
        lines: vec![
            "fn main() {".into(),
            "    let s = \"a string\"; // and a comment".into(),
            "}".into(),
        ],
        closed: true,
    };
    let lines = render_block(&block, 100, &opts());
    let body: Vec<String> = text(&lines)
        .into_iter()
        .filter_map(|l| l.strip_prefix("│ ").map(str::to_string))
        .collect();
    assert_eq!(
        body,
        vec![
            "fn main() {",
            "    let s = \"a string\"; // and a comment",
            "}"
        ]
    );
    // …and it is actually painted.
    assert!(has_role(&lines, Role::Keyword), "{lines:?}");
    assert!(has_role(&lines, Role::StringLit), "{lines:?}");
    assert!(has_role(&lines, Role::Comment), "{lines:?}");
}

#[test]
fn every_block_kind_renders() {
    for b in lex(MARKDOWN) {
        assert!(!render_block(&b, 72, &opts()).is_empty(), "{b:?}");
    }
}

/// `render_blocks` is what a host draws a finished reply with: a blank row
/// between blocks, none at the end, and the same text a streamed render ends
/// with.
#[test]
fn a_whole_document_has_one_blank_row_between_blocks() {
    let blocks = lex(MARKDOWN);
    let lines = render_blocks(&blocks, 72, &opts());
    assert!(!lines.last().unwrap().is_empty());
    let blanks = lines.iter().filter(|l| l.is_empty()).count();
    assert_eq!(blanks, blocks.len() - 1, "{:#?}", text(&lines));
    let mut md = IncrementalMarkdown::new();
    md.push(MARKDOWN);
    assert_eq!(render_blocks(md.blocks(), 72, &opts()), lines);
}

mod html {
    //! Raw HTML had no block of its own: `html_block` fell to the catch-all in
    //! `block_of`, which builds a `Block::Paragraph`, and a paragraph joins its
    //! lines and re-wraps the result. A `<picture>` written as four lines came
    //! out as one run of prose, broken in the middle of a URL. Reported on a
    //! README.

    use super::*;
    use crate::markdown::parse::Block;

    /// The block from the README that reported this, with the hosts shortened so
    /// the test is about the join rather than about a 90-character URL.
    const PICTURE: &str = "<picture>\n  <source media=\"(prefers-color-scheme: dark)\" srcset=\"a-dark.svg\">\n  <img src=\"a-light.png\" width=\"800\" height=\"167\">\n</picture>\n";

    fn rows(src: &str, width: usize) -> Vec<String> {
        text(&render(src, width))
    }

    #[test]
    fn a_raw_html_block_keeps_its_source_lines() {
        let r = rows(PICTURE, 200);
        assert_eq!(r.len(), 4, "{r:#?}");
        assert!(r[0].starts_with("<picture>"), "{r:#?}");
        assert!(r[1].contains("<source") && !r[1].contains("<img"), "{r:#?}");
        assert!(r[2].contains("<img") && !r[2].contains("<source"), "{r:#?}");
        assert!(r[3].starts_with("</picture>"), "{r:#?}");
    }

    #[test]
    fn an_html_block_is_a_block_of_its_own() {
        let blocks = lex(PICTURE);
        assert!(
            matches!(blocks.first(), Some(Block::Html { .. })),
            "{blocks:#?}"
        );
    }
}

mod tables {
    //! The table a real session reported as broken: a GFM table had no block
    //! of its own, so it lexed as a paragraph and wrapped as prose.
    use super::*;
    use crate::markdown::parse::runs_text;

    /// The table from the session that reported this, verbatim.
    const BOARD: &str = "| branch | commits | status |\n\
        |---|---|---|\n\
        | `autocompact` | `1129111`, `aeee854`, `2c0c6c4` | done, tested, unmerged |\n\
        | `webfetch` | `f363cb0` | done, tested (18 + tools 509 + harnessd offline), unmerged |\n\
        | `main` | moved to `7056c64` (your intent + plan commits) | — |\n";

    fn rows(src: &str, width: usize) -> Vec<String> {
        text(&render(src, width))
    }

    /// A cell's plain text. The model holds runs; a test asserting on a table's
    /// contents means the text in it.
    fn cells(v: &[Vec<Run>]) -> Vec<String> {
        v.iter().map(|c| runs_text(c)).collect()
    }

    #[test]
    fn a_nested_list_is_indented_under_the_item_it_belongs_to() {
        // §2.7's missing half. A sub-bullet used to render in its parent's
        // column, because the walk that flattens nested lists into one vector
        // threw the depth away and the renderer had a single indent level.
        let r = rows("- top\n  - sub\n    - deeper\n- top again\n", 80);
        let lead = |l: &str| l.len() - l.trim_start().len();
        let at: Vec<usize> = r.iter().map(|l| lead(l)).collect();
        assert_eq!(at, vec![0, 2, 4, 0], "{r:#?}");
        assert!(r[1].contains("sub"), "{r:#?}");
        assert!(r[2].contains("deeper"), "{r:#?}");

        // An `1. ` sub-list written at three or four spaces lands on the same
        // step as a `- ` one at two — what rounding to an even column is for.
        let two = rows("- a\n  1. one\n", 80);
        let four = rows("- a\n    1. one\n", 80);
        assert_eq!(lead(&two[1]), lead(&four[1]), "{two:#?} {four:#?}");
        assert_eq!(lead(&two[1]), 2, "{two:#?}");

        // And the step is capped, so a deeply nested list cannot walk off the
        // width. Six levels deep, which is past the cap: the last two flatten
        // onto 8 rather than continuing 10 and 12.
        let deep = rows(
            "- a\n  - b\n    - c\n      - d\n        - e\n          - f\n",
            80,
        );
        let at: Vec<usize> = deep.iter().map(|l| lead(l)).collect();
        assert_eq!(at, vec![0, 2, 4, 6, 8, 8], "{deep:#?}");
    }

    /// A wrapped item's continuation lines up under its own text, not under
    /// the marker, measured in columns (`·` is two bytes and one column).
    #[test]
    fn a_wrapped_item_continues_under_its_text() {
        let r = rows(
            "- one two three four five six seven eight nine ten eleven twelve\n",
            20,
        );
        assert!(r.len() > 1, "{r:#?}");
        assert!(r[0].starts_with("· one"), "{r:#?}");
        for l in &r[1..] {
            assert!(l.starts_with("  ") && !l.starts_with("   "), "{r:#?}");
        }
    }

    /// A model that writes `1.` for every item: every markdown renderer
    /// numbers those 1, 2, 3 — the repeated `1.` is an idiom, not a claim —
    /// so `start + i` is the right rule.
    #[test]
    fn a_loose_ordered_list_counts_up_rather_than_echoing_a_repeated_marker() {
        let r = rows("1. a\n\n1. b\n\n1. c\n", 80);
        let starts: Vec<&str> = r.iter().map(|l| &l[..2.min(l.len())]).collect();
        assert_eq!(starts, vec!["1.", "2.", "3."], "{r:#?}");
        // The written number of the FIRST item is kept, so a list that starts at
        // seven stays at seven — the model phrasing its own list is not
        // corrected away.
        let r = rows("7. seven\n8. eight\n", 80);
        assert!(r[0].starts_with("7. "), "{r:#?}");
        assert!(r[1].starts_with("8. "), "{r:#?}");
    }

    /// The marker's kind and its number are the item's own, not the block's. A
    /// `-` under a `1.` is still a bullet, and a nested `1.` restarts at its own
    /// first number rather than carrying its parent's count on.
    #[test]
    fn a_nested_item_keeps_its_own_marker_and_restarts_its_own_count() {
        // The reported shape: two numbered points, a bullet list under the
        // second. They read `3.` and `4.` — the parent's counter, still running.
        let r = rows(
            "1. check the stack\n2. compare to the profiler\n   - information\n   - perf penalty\n",
            80,
        );
        assert_eq!(
            r,
            vec![
                "1. check the stack",
                "2. compare to the profiler",
                "  · information",
                "  · perf penalty",
            ],
            "{r:#?}"
        );

        // A nested ORDERED list restarts at its own first number: `1. sub` is 1,
        // not 3. The same counter running on, seen from the other side.
        let r = rows("1. a\n   1. sub\n   2. sub two\n2. b\n", 80);
        assert_eq!(
            r,
            vec!["1. a", "  1. sub", "  2. sub two", "2. b"],
            "{r:#?}"
        );
    }

    /// A bullet is structure and is faint; an ordered list's number is content
    /// and is not.
    #[test]
    fn a_bullet_is_faint_and_a_number_is_not() {
        let l = render("- a\n", 80);
        assert_eq!(span_of(&l, "· ")[0].style.top(), Role::Faint);
        let l = render("1. a\n", 80);
        assert!(l[0].spans[0].content.starts_with("1. "), "{l:?}");
        assert_eq!(l[0].spans[0].style.top(), Role::Plain);
    }

    #[test]
    fn a_table_is_a_table_and_not_a_paragraph_of_pipes() {
        let blocks = lex(BOARD);
        assert_eq!(blocks.len(), 1, "{blocks:#?}");
        let Block::Table { head, align, rows } = &blocks[0] else {
            panic!("not a table: {blocks:#?}");
        };
        assert_eq!(cells(head), ["branch", "commits", "status"]);
        assert_eq!(align, &[Align::Left, Align::Left, Align::Left]);
        assert_eq!(rows.len(), 3);
        assert_eq!(
            cells(&rows[2]),
            ["main", "moved to 7056c64 (your intent + plan commits)", "—"]
        );
    }

    #[test]
    fn the_columns_line_up_and_nothing_is_lost() {
        let lines = render(BOARD, 120);
        let out = text(&lines);
        let screen = out.join("\n");
        for want in [
            "branch",
            "autocompact",
            "1129111",
            "webfetch",
            "f363cb0",
            "harnessd offline",
            "7056c64",
        ] {
            assert!(screen.contains(want), "{want} missing:\n{screen}");
        }
        // The frame is a box: a top rule with corners, a bar at each edge of every
        // row, a rule under the header, and a bottom rule. A table reads as a table.
        assert!(
            out[0].starts_with('╔') && out[0].contains('╤') && out[0].ends_with('╗'),
            "no top rule:\n{screen}"
        );
        assert!(
            out.last()
                .is_some_and(|l| l.starts_with('╚') && l.ends_with('╝')),
            "no bottom rule:\n{screen}"
        );
        // The rules are exactly as wide as the rows, and every join sits on the bar
        // it joins: a rule narrower than its rows is a line floating over the body.
        let width_of = |l: &str| l.chars().count();
        let row_width = width_of(&out[1]);
        for r in [&out[0], &out[2], out.last().unwrap()] {
            assert_eq!(
                width_of(r),
                row_width,
                "a rule is as wide as the rows it frames:\n{screen}"
            );
        }
        let glyph_at = |l: &str, want: &[char]| {
            l.chars()
                .enumerate()
                .filter(|(_, c)| want.contains(c))
                .map(|(i, _)| i)
                .collect::<Vec<_>>()
        };
        let bars = glyph_at(&out[1], &['│', '║']);
        for (rule, join) in [(&out[0], '╤'), (&out[2], '╪')] {
            let joins = glyph_at(rule, &[join]);
            let inner = bars[1..bars.len() - 1].to_vec();
            assert_eq!(
                joins, inner,
                "every join sits on the bar beside it:\n{screen}"
            );
        }
        // The separator column sits at the same place on the header and on the
        // first body row — which is the whole claim a table makes.
        let bar = |l: &str| {
            l.char_indices()
                .filter(|(_, c)| *c == '│' || *c == '║')
                .map(|(i, _)| i)
                .collect::<Vec<_>>()
        };
        let header = &out[1];
        let first_row = &out[3];
        assert!(header.starts_with('║') && header.ends_with('║'), "{screen}");
        assert!(
            first_row.starts_with('║') && first_row.ends_with('║'),
            "{screen}"
        );
        assert_eq!(
            bar(header),
            bar(first_row),
            "header and first row disagree:\n{screen}"
        );
        for l in &lines {
            assert!(l.width() <= 120, "{} columns: {:?}", l.width(), l.plain());
        }
        // The header text is strong, and the box has two weights: the frame's edges and
        // the rule under the header are bold, the separators between cells are plain.
        assert_eq!(span_of(&lines, "branch")[0].style.top(), Role::Strong);
        assert_eq!(
            lines[0].spans[0].style.top(),
            Role::Strong,
            "the top rule is the frame's edge: {}",
            lines[0].plain()
        );
        assert_eq!(
            lines[2].spans[0].style.top(),
            Role::Strong,
            "the header rule: {}",
            lines[2].plain()
        );
        assert_eq!(
            lines.last().unwrap().spans[0].style.top(),
            Role::Strong,
            "the bottom rule is the frame's edge"
        );
        // A rule between two body rows is plain: the grid, not the frame.
        let inner_rule = &lines[4];
        assert!(
            inner_rule.plain().starts_with('╟') && inner_rule.plain().contains('┼'),
            "a body row's rule: {:?}",
            inner_rule.plain()
        );
        assert_eq!(
            inner_rule.spans[0].style.top(),
            Role::Plain,
            "the rule between body rows is the grid's weight"
        );
        // A body row: the first span is the left edge (bold), the last is the right edge
        // (bold), and the separators between cells are plain.
        let body = &lines[3];
        assert_eq!(body.spans[0].content.as_ref() as &str, "║");
        assert_eq!(body.spans[0].style.top(), Role::Strong, "left edge");
        assert_eq!(body.spans.last().unwrap().content.as_ref() as &str, " ║");
        assert_eq!(
            body.spans.last().unwrap().style.top(),
            Role::Strong,
            "right edge"
        );
        // Every separator but the last: the last one is the frame's right edge, and it
        // carries the same ` │` text.
        let inner: Vec<Role> = body
            .spans
            .iter()
            .take(body.spans.len() - 1)
            .filter(|sp| sp.content.as_ref() as &str == " │")
            .map(|sp| sp.style.top())
            .collect();
        assert!(
            !inner.is_empty(),
            "the table has inner separators: {body:?}"
        );
        assert!(
            inner.iter().all(|r| *r == Role::Plain),
            "inner separators are plain: {inner:?}"
        );
    }

    #[test]
    fn a_narrow_terminal_wraps_the_wide_column_and_keeps_the_short_ones() {
        let lines = render(BOARD, 60);
        let screen = joined(&lines);
        for l in &lines {
            assert!(l.width() <= 60, "{} columns: {:?}", l.width(), l.plain());
        }
        // The long status text is wrapped, not cut: every word still there.
        assert!(screen.contains("harnessd"), "{screen}");
        assert!(screen.contains("unmerged"), "{screen}");
        // And the narrow `branch` column was not taken down with it.
        assert!(screen.contains("autocompact"), "{screen}");
    }

    #[test]
    fn alignment_and_escaped_pipes_are_honoured() {
        let src = "| n | name | size |\n|--:|:----:|:-----|\n| 1 | a\\|b | wide |\n";
        let blocks = lex(src);
        let Block::Table { align, rows, .. } = &blocks[0] else {
            panic!("{blocks:#?}")
        };
        assert_eq!(align, &[Align::Right, Align::Center, Align::Left]);
        assert_eq!(
            rows[0][1],
            vec![Run {
                text: "a|b".into(),
                style: InlineStyle::Plain,
                link: None,
            }],
            "an escaped pipe is a pipe, not a cell break"
        );
        let out = super::tables::rows(src, 40);
        // Right-aligned `n`: the digit sits at the column's right edge, under
        // the header's own right edge. With the box, the first bar is the edge
        // and the second is the first inner separator.
        let col = |l: &str| l.match_indices('│').nth(1).map(|(i, _)| i).unwrap_or(0);
        assert_eq!(col(&out[1]), col(&out[3]), "{out:#?}");
    }

    #[test]
    fn a_paragraph_with_a_pipe_in_it_is_still_a_paragraph() {
        for src in [
            "run `a | b` to pipe it\n",
            "| this looks like a row |\nbut the next line is prose\n",
            "|---|---|\n",
        ] {
            let blocks = lex(src);
            assert!(
                !blocks.iter().any(|b| matches!(b, Block::Table { .. })),
                "{src:?} lexed as a table: {blocks:#?}"
            );
        }
    }

    /// A table arriving a few bytes at a time renders the same as one that
    /// arrived whole — the window freezes only at blank lines, and a table has
    /// none inside it.
    #[test]
    fn a_streamed_table_is_the_same_table() {
        let mut md = IncrementalMarkdown::new();
        for chunk in BOARD.as_bytes().chunks(7) {
            md.push(std::str::from_utf8(chunk).unwrap());
        }
        let streamed: Vec<&Block> = md.blocks().collect();
        assert_eq!(streamed.len(), 1, "{streamed:#?}");
        assert!(matches!(streamed[0], Block::Table { .. }), "{streamed:#?}");
    }
}

mod inline_render {
    use super::*;

    /// The whole point of the workstream, asserted on the rendered output: a
    /// model's `**bold**` is bold on the screen and the asterisks are not.
    #[test]
    fn markers_are_styles_on_the_screen_and_not_characters() {
        let l = render("plain **bold** and `code` and ~~struck~~ end\n", 60);
        assert_eq!(joined(&l), "plain bold and code and struck end");
        assert!(
            span_of(&l, "bold")[0].style.attrs.contains(Attrs::BOLD),
            "{l:?}"
        );
        assert_eq!(span_of(&l, "code")[0].style.top(), Role::Code, "{l:?}");
        assert!(
            span_of(&l, "struck")[0].style.attrs.contains(STRUCK),
            "{l:?}"
        );
    }

    /// A `*` that is not emphasis is text, on the screen as in the model.
    #[test]
    fn a_literal_asterisk_survives_the_renderer() {
        let l = render("2 * 3 = 6\n", 40);
        assert_eq!(joined(&l), "2 * 3 = 6");
        assert!(
            !spans(&l).any(|s| s.style.attrs.contains(Attrs::ITALIC)),
            "{l:?}"
        );
    }

    /// Emphasis inside a container keeps the container: bold in a quote is
    /// still faint, and a code span in a heading keeps the heading's weight.
    #[test]
    fn inline_styles_compose_with_their_block() {
        let l = render("> a **b** c\n", 40);
        let b = span_of(&l, "b")[0];
        assert_eq!(b.style.top(), Role::Faint);
        assert!(b.style.attrs.contains(Attrs::BOLD));
        assert_eq!(span_of(&l, " c")[0].style.top(), Role::Faint);
        let l = render("## the `x` thing\n", 40);
        assert_eq!(span_of(&l, "x")[0].style.top(), Role::Code);
        assert!(span_of(&l, "x")[0].style.attrs.contains(Attrs::BOLD));
        assert_eq!(span_of(&l, " thing")[0].style.top(), Role::Subheading);
    }

    /// A code span in a quote stays faint under its colour, as letibot drew it: the
    /// quote is set back, the code in it is set back with it.
    #[test]
    fn a_code_span_in_a_quote_keeps_the_quote_under_it() {
        let l = render("> see `x` here\n", 40);
        let x = span_of(&l, "x")[0];
        assert_eq!(x.style.top(), Role::Code);
        assert_eq!(
            x.style.roles().collect::<Vec<_>>(),
            vec![Role::Faint, Role::Code]
        );
        let l = render("see `x` here\n", 40);
        assert_eq!(
            span_of(&l, "x")[0].style.roles().collect::<Vec<_>>(),
            vec![Role::Code]
        );
    }

    /// Two captures side by side are two spans even when they mean the same thing:
    /// `assert_eq` and `!` are separate runs on the row a string host prints.
    #[test]
    fn adjacent_captures_of_one_role_stay_separate_spans() {
        let l = render("```rust\nassert_eq!(a, b);\n```\n", 60);
        let row = &l[1];
        let kw: Vec<&str> = row
            .spans
            .iter()
            .filter(|s| s.style.top() != Role::Plain && s.style.top() != Role::Faint)
            .map(|s| s.content.as_str())
            .collect();
        assert!(
            kw.starts_with(&["assert_eq", "!"]),
            "the macro name and its bang were merged: {kw:?}"
        );
    }

    /// Heading levels are different roles, and the hashes stay, faint.
    #[test]
    fn heading_levels_carry_their_role_and_their_hashes() {
        for (src, role) in [
            ("# a\n", Role::Heading),
            ("## a\n", Role::Subheading),
            ("### a\n", Role::Strong),
        ] {
            let l = render(src, 40);
            assert_eq!(joined(&l), src.trim_end());
            assert_eq!(span_of(&l, "a")[0].style.top(), role);
            assert_eq!(l[0].spans[0].style.top(), Role::Faint);
        }
    }

    /// Everything a real answer contains, rendered without losing a word —
    /// a projection that drops a block or a run produces a plausible screen,
    /// and only comparing against the source's words catches it.
    #[test]
    fn a_whole_answer_renders_every_word_it_was_written_with() {
        let src = "\
## Why the cache missed

The short answer is `reasoning_content`. Three things had to line up:

1. The dialect replays prior reasoning.
2. The ledger appends **ids**, never re-derived text.

```rust
let a = 1;
```

> Note that **committed** tokens are what matters.

| n | name |
|--:|:-----|
| 1 | a\\|b |

---

done
";
        let lines = render(src, 72);
        let text = joined(&lines);
        for word in [
            "Why the cache missed",
            "reasoning_content",
            "line up",
            "The dialect replays",
            "never re-derived text",
            "let a = 1;",
            "committed",
            "tokens are what matters",
            "a|b",
            "done",
        ] {
            assert!(text.contains(word), "{word:?} is missing from: {text}");
        }
        assert!(!text.contains("**"), "{text}");
        assert!(
            !text.contains("|--:"),
            "the delimiter row reached the screen: {text}"
        );
        // The hashes *do* stay, and deliberately: the heading arm keeps them
        // faint so the level survives a monochrome palette. What must not reach
        // the screen is a marker *inside* prose.
        assert!(
            text.lines().next().is_some_and(|l| l.starts_with("## Why")),
            "the level marker is drawn: {text}"
        );
        // The markers that did not reach the screen are meanings that did.
        assert!(
            spans(&lines).any(|s| s.style.attrs.contains(Attrs::BOLD)),
            "nothing came out bold"
        );
        assert!(has_role(&lines, Role::Code), "nothing came out as code");
    }

    /// The whole of a real message, rendered. The fixture is the exact bytes
    /// from the store, and the failure it pins was visible: ten numbered items
    /// rendered with their `**` showing and the whole message in code cyan,
    /// because a code span in the first paragraph closed three kilobytes
    /// later.
    #[test]
    fn a_real_message_renders_without_its_markers() {
        const REAL: &str = include_str!("../../../tests/fixtures/markdown/streamed-message.md");
        let lines = render(REAL, 200);
        let text = joined(&lines);
        for n in 1..=10 {
            assert!(
                !text.contains(&format!("**{n}.")),
                "item {n} kept its markers:\n{text}"
            );
        }
        assert!(
            spans(&lines).any(|s| s.style.attrs.contains(Attrs::BOLD)),
            "nothing came out bold"
        );
        assert!(has_role(&lines, Role::Code), "nothing came out as code");
        // Most of the message is not code: the swallowed-message bug made it all
        // code-coloured.
        let code_cols: usize = spans(&lines)
            .filter(|s| s.style.top() == Role::Code)
            .map(|s| s.content.len())
            .sum();
        assert!(code_cols * 4 < text.len(), "{code_cols} of {}", text.len());
        // Every item is still on the screen, and the last line of the 100-line
        // fence.
        for n in 1..=10 {
            assert!(text.contains(&format!("\n{n}. ")), "item {n} is missing");
        }
        assert!(text.contains("fn f99()"), "the long code block is missing");
        assert!(text.contains("a|b"), "the escaped pipe is missing");
    }
}

mod a_fence_is_coloured_only_if_it_names_a_language {
    use super::*;

    /// The language in the info string is what gets coloured, and nothing
    /// else is. A fence that names no language renders its frame with no
    /// label and its body plain — guessing one from the shape of the text is
    /// the kind of invention a head should not do, and this test is how a
    /// reader tells a plain block from a broken painter. The rule carries no
    /// label either. The *content* being a fence does not make it one:
    /// inside a four-backtick block the line ```rust is bytes about a fence.
    #[test]
    fn a_fence_with_a_language_is_coloured_and_one_without_is_not() {
        let named = render("```rust\nfn main() {}\n```\n", 60);
        assert!(joined(&named).contains("┌─ rust"));
        assert!(has_role(&named, Role::Keyword), "{named:?}");

        // C++ has a grammar of its own: a ```cpp fence used to render plain text.
        for token in ["cpp", "c++", "cc", "cxx", "hpp", "hh", "hxx"] {
            let cpp = render(&format!("```{token}\nclass A {{}};\n```\n"), 60);
            assert!(
                joined(&cpp).contains("┌─ cpp"),
                "{token}: the label names the language: {cpp:?}"
            );
            assert!(
                has_role(&cpp, Role::Keyword),
                "{token}: no keyword role: {cpp:?}"
            );
        }

        // AQL has a vendored grammar of its own, and a ```aql fence is coloured by it.
        let aql = render("```aql\nFOR x IN coll RETURN x\n```\n", 60);
        assert!(joined(&aql).contains("┌─ aql"), "{aql:?}");
        assert!(has_role(&aql, Role::Keyword), "{aql:?}");

        // The langs4 batch: the label is `Lang::name()`'s spelling (so ```proto
        // reads protobuf), and the grammar's own query colours the body.
        for (token, label, body, role) in [
            ("proto", "protobuf", "message A {}\n", Role::Keyword),
            (
                "xml",
                "xml",
                "<?xml version=\"1.0\"?>\n<a/>\n",
                Role::Keyword,
            ),
            ("cmake", "cmake", "if(TRUE)\nendif()\n", Role::Keyword),
            ("regex", "regex", "[a-z]+\n", Role::NumberLit),
            ("julia", "julia", "const x = 1\n", Role::Keyword),
            // `f` is captured as `string.special.symbol` and then as
            // `function`: the later capture wins, as it does in `classes`.
            ("erlang", "erlang", "f(X) -> X.\n", Role::FuncName),
            (
                "graphql",
                "graphql",
                "type Query {\n  hello: String\n}\n",
                Role::Keyword,
            ),
            // The label is `Lang::name()`'s, so a ```scad fence reads `openscad`.
            ("scad", "openscad", "cube(10);\n", Role::FuncName),
            (
                "openscad",
                "openscad",
                "module m() { let ($fn = 12) circle(r = 2); }\n",
                Role::Keyword,
            ),
        ] {
            let out = render(&format!("```{token}\n{body}```\n"), 60);
            assert!(
                joined(&out).contains(&format!("┌─ {label}")),
                "{token}: the label names the language: {out:?}"
            );
            assert!(has_role(&out, role), "{token}: no {role:?} role: {out:?}");
        }

        let bare = render("```\nfn main() {}\n```\n", 60);
        let out = joined(&bare);
        assert!(!out.contains("┌─ code"), "invented a label: {out:?}");
        assert!(out.contains("┌─"), "the frame is drawn: {out:?}");
        assert!(!has_role(&bare, Role::Keyword), "invented a language");
        assert!(!has_role(&bare, Role::StringLit), "invented a language");
        assert!(!out.contains("┌─ "), "a label follows the frame: {out:?}");
        assert!(out.contains("└─"), "{out:?}");

        // A four-backtick block holding a three-backtick fence: the fence's
        // own length is the author's signal — the backticks are the content,
        // not a marker, so the demonstration must be visible.
        let quoted = lex("````\n```rust\nlet a = 1;\n```\n````\n");
        assert_eq!(quoted.len(), 1, "{quoted:#?}");
        let out = joined(&render_block(&quoted[0], 60, &opts()));
        assert!(
            !out.contains("┌─ rust"),
            "the inner fence was interpreted: {out:?}"
        );
        for line in ["```rust", "let a = 1;", "```"] {
            assert!(out.contains(line), "{line:?} is missing from {out:?}");
        }
        // No box inside the box: one frame, not two.
        assert_eq!(out.matches("┌─").count(), 1, "{out:?}");
        assert_eq!(out.matches("└─").count(), 1, "{out:?}");

        // The outer fence can name the language being demonstrated, and then
        // the *label* says so even though the body is plain.
        let teaching = lex("````markdown\n```rust\nlet a = 1;\n```\n````\n");
        assert_eq!(teaching.len(), 1, "{teaching:#?}");
        let out = joined(&render_block(&teaching[0], 60, &opts()));
        assert!(out.contains("┌─ markdown"), "{out:?}");
        assert!(out.contains("```rust"), "the demo was eaten: {out:?}");
        assert!(!out.contains("┌─ rust"), "{out:?}");
    }

    /// An open fence says so in its frame: the last block of a streaming reply
    /// is usually one, and it has to render without waiting.
    #[test]
    fn an_open_fence_says_it_is_still_being_written() {
        let out = joined(&render("```rust\nfn a() {\n", 60));
        assert!(out.ends_with("└─ (still writing…)"), "{out:?}");
    }

    /// Two captures over the same bytes resolve the way the editor's
    /// highlighter resolves them: the later one wins. In C++ a member call
    /// captures the field as `property` and then the call as `function`,
    /// which is a `Role::FuncName`; keeping the earlier capture painted the
    /// first call in a fence blue and the second yellow, while the same code
    /// in a file was blue on both lines.
    #[test]
    fn a_later_capture_wins_over_an_earlier_one_on_the_same_bytes() {
        let out = render(
            "```cpp\n    .setIntroducedIn(30906)\n    .setIntroducedIn(31002)\n```\n",
            60,
        );
        let roles: Vec<Vec<Role>> = out
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .filter(|s| s.content == "setIntroducedIn")
                    .map(|s| s.style.top())
                    .collect::<Vec<_>>()
            })
            .filter(|r| !r.is_empty())
            .collect();
        assert_eq!(
            roles,
            vec![vec![Role::FuncName], vec![Role::FuncName]],
            "{out:?}"
        );
    }
}

mod a_fence_is_outdented_by_its_common_indent {
    use super::*;

    fn row_text(rows: &[Vec<Span>]) -> Vec<String> {
        rows.iter()
            .map(|r| r.iter().map(|s| s.content.as_str()).collect())
            .collect()
    }

    /// Every line of a fence indented alike loses that indent, and the
    /// keyword colour follows the shift instead of staying at old columns.
    #[test]
    fn an_indented_cpp_fence_starts_at_column_zero() {
        let out = render("```cpp\n    class A {\n        int x;\n    };\n```\n", 60);
        assert_eq!(
            text(&out),
            vec!["┌─ cpp", "│ class A {", "│     int x;", "│ };", "└─"],
            "{out:?}"
        );
        assert!(
            spans(&out).any(|s| s.content == "class" && s.style.top() == Role::Keyword),
            "the keyword colour did not follow the shift: {out:?}"
        );
    }

    /// A line already at column 0 pins the common indent to 0: nothing moves.
    #[test]
    fn a_line_at_column_zero_leaves_the_fence_unchanged() {
        let out = render("```cpp\nclass A {\n    int x;\n};\n```\n", 60);
        assert_eq!(
            text(&out),
            vec!["┌─ cpp", "│ class A {", "│     int x;", "│ };", "└─"],
            "{out:?}"
        );
    }

    /// Blank and whitespace-only lines do not set the common indent and cannot
    /// drag it down to zero.
    #[test]
    fn blank_lines_do_not_drag_the_common_indent_down() {
        let out = render(
            "```cpp\n    class A {\n\n  \n        int x;\n    };\n```\n",
            60,
        );
        let rows = text(&out);
        assert_eq!(rows.len(), 7, "{rows:?}");
        assert_eq!(rows[1], "│ class A {");
        assert_eq!(rows[2].trim_end(), "│", "a blank line: {rows:?}");
        assert_eq!(rows[3].trim_end(), "│", "a space-only line: {rows:?}");
        assert_eq!(rows[4], "│     int x;");
        assert_eq!(rows[5], "│ };");
    }

    /// A late, less-indented line shrinks the common indent and changes the
    /// outdented text at its START. The stream rebuilds from zero rather than
    /// keeping a parse of the old, differently-indented text.
    #[test]
    fn a_later_less_indented_line_rebuilds_the_stream() {
        let all = vec![
            "        class A {".to_string(),
            "            int x;".to_string(),
            "    };".to_string(),
        ];
        let mut whole = CodePaint::new("cpp");
        whole.feed(&all, true);
        let expected = row_text(&whole.lines());
        assert_eq!(
            expected,
            vec!["    class A {", "        int x;", "};"],
            "a whole feed outdents by the common indent"
        );

        let mut streamed = CodePaint::new("cpp");
        streamed.feed(&all[..2], false);
        streamed.feed(&all, true);
        assert_eq!(streamed.lines(), whole.lines());
        assert_eq!(row_text(&streamed.lines()), expected);
    }
}

mod code_blocks_trim_blank_edges {
    use super::*;

    fn row_text(rows: &[Vec<Span>]) -> Vec<String> {
        rows.iter()
            .map(|r| r.iter().map(|s| s.content.as_str()).collect())
            .collect()
    }

    fn no_blank_row_inside(out: &[Line], label: &str) {
        let rows = text(out);
        for r in rows
            .iter()
            .filter(|r| r.starts_with('│'))
            .take(rows.len().saturating_sub(2))
        {
            assert!(
                !r.trim_start_matches('│').trim().is_empty(),
                "{label}: blank row inside the frame: {rows:?}"
            );
        }
    }

    /// An indented block whose source has a trailing blank line draws no
    /// blank row before the bottom of its frame.
    #[test]
    fn an_indented_block_draws_no_trailing_blank_row() {
        let src = "text\n\n    a\n    b\n    \n\nmore\n";
        let out = render(src, 60);
        let rows = text(&out);
        assert!(
            rows.iter().any(|r| r == "│ a"),
            "the code rows are drawn: {rows:?}"
        );
        assert!(
            rows.iter().any(|r| r == "│ b"),
            "the code rows are drawn: {rows:?}"
        );
        assert_eq!(
            rows.iter()
                .filter(|r| r.starts_with('│') && r.trim_start_matches('│').trim().is_empty())
                .count(),
            0,
            "a blank row inside the frame: {rows:?}"
        );
        no_blank_row_inside(&out, "indented block");
    }

    /// The two CONTRIBUTING.md blocks the operator reproduced: the gdb command
    /// and the backtrace command lines.
    #[test]
    fn the_contributing_blocks_draw_no_blank_row() {
        let gdb = lex("    gdb /usr/sbin/arangod /var/tmp/*25216*\n");
        let out = gdb
            .iter()
            .flat_map(|b| render_block(b, 60, &opts()))
            .collect::<Vec<_>>();
        assert_eq!(
            text(&out),
            vec!["┌─", "│ gdb /usr/sbin/arangod /var/tmp/*25216*", "└─"],
            "{out:?}"
        );
        let bt = lex("    backtrace full\n    thread apply all bt\n\n");
        let out = bt
            .iter()
            .flat_map(|b| render_block(b, 60, &opts()))
            .collect::<Vec<_>>();
        assert_eq!(
            text(&out),
            vec!["┌─", "│ backtrace full", "│ thread apply all bt", "└─"],
            "{out:?}"
        );
    }

    /// Fence content that begins or ends with a blank line loses those rows;
    /// blank lines between content lines stay.
    #[test]
    fn a_fence_trims_blank_edges_and_keeps_interior_blanks() {
        let out = render("```\n\ngdb x\n\n```\n", 60);
        assert_eq!(
            text(&out),
            vec!["┌─", "│ gdb x", "└─"],
            "leading and trailing blank fence rows are hidden: {out:?}"
        );
        let out = render("```\n\na\n\nb\n\n```\n", 60);
        assert_eq!(
            text(&out),
            vec!["┌─", "│ a", "│ ", "│ b", "└─"],
            "an interior blank stays: {out:?}"
        );
    }

    /// A fence whose only lines are blank still draws no content row.
    #[test]
    fn a_fence_of_only_blank_lines_draws_no_content_row() {
        let out = render("```\n\n\n```\n", 60);
        assert_eq!(text(&out), vec!["┌─", "└─"], "{out:?}");
    }

    /// A line that is trailing-blank on one feed becomes interior when the
    /// next line arrives. The streamed result must equal one whole feed.
    #[test]
    fn a_trailing_blank_that_later_becomes_interior_matches_a_whole_feed() {
        let all = vec!["gdb x".to_string(), "".to_string(), "more".to_string()];
        let mut whole = CodePaint::new("");
        whole.feed(&all, true);
        let expected = row_text(&whole.lines());
        assert_eq!(expected, vec!["gdb x", "", "more"]);

        let mut streamed = CodePaint::new("");
        streamed.feed(&all[..2], false);
        assert_eq!(row_text(&streamed.lines()), vec!["gdb x"]);
        streamed.feed(&all, true);
        assert_eq!(streamed.lines(), whole.lines());
        assert_eq!(row_text(&streamed.lines()), expected);
    }

    /// A leading blank line becomes interior the same way when text before it
    /// is impossible, but a fence that starts blank and then gets content
    /// must match the whole feed too.
    #[test]
    fn a_leading_blank_that_stays_leading_never_draws() {
        let all = vec!["".to_string(), "gdb x".to_string(), "".to_string()];
        let mut whole = CodePaint::new("cpp");
        whole.feed(&all, true);
        let expected = row_text(&whole.lines());
        assert_eq!(expected, vec!["gdb x"]);

        let mut streamed = CodePaint::new("cpp");
        streamed.feed(&all[..1], false);
        assert_eq!(row_text(&streamed.lines()), Vec::<String>::new());
        streamed.feed(&all, true);
        assert_eq!(streamed.lines(), whole.lines());
        assert_eq!(row_text(&streamed.lines()), expected);
    }
}

mod code_fences_are_coloured_by_rano {
    use super::*;

    fn painted(fence: &str, body: &str) -> Vec<Line> {
        let src = format!("```{fence}\n{body}```\n");
        let b = lex(&src);
        let Some(Block::Code { .. }) = b.first() else {
            panic!("not a code block: {b:#?}")
        };
        render_block(&b[0], 72, &opts())
    }

    fn syntax(lines: &[Line]) -> bool {
        spans(lines).any(|s| !matches!(s.style.top(), Role::Plain | Role::Faint))
    }

    /// These languages were rendered plain by the hand-written lexer before —
    /// it knew ten, and none of these was among them.
    #[test]
    fn languages_the_old_lexer_did_not_know_are_coloured() {
        for (fence, body, header) in [
            ("tsx", "const App = () => <div>hi</div>;\n", "tsx"),
            ("lua", "local function f(x)\n  return x + 1\nend\n", "lua"),
            (
                "ruby",
                "def greet(name)\n  puts \"hi #{name}\"\nend\n",
                "ruby",
            ),
            (
                "diff",
                "--- a/f.rs\n+++ b/f.rs\n@@ -1 +1 @@\n-old\n+new\n",
                "diff",
            ),
            ("clojure", "(defn f [x] (+ x 1))\n", "clojure"),
            ("sql", "SELECT id FROM t WHERE n > 1;\n", "sql"),
        ] {
            let out = painted(fence, body);
            assert!(
                joined(&out).contains(header),
                "{fence}: no `{header}` in the header: {out:?}"
            );
            assert!(syntax(&out), "{fence} was rendered with no colour: {out:?}");
            // And the text survives the painting, which is the invariant
            // everything else rests on.
            assert!(
                joined(&out).contains(body.lines().next().unwrap()),
                "{fence}"
            );
        }
    }

    /// The header names the grammar that ran, not the fence's spelling — one
    /// thing is named once.
    #[test]
    fn the_header_names_the_grammar_that_ran() {
        assert!(joined(&painted("rust", "fn main() {}\n")).contains("┌─ rust"));
        assert!(
            joined(&painted("rs", "fn main() {}\n")).contains("┌─ rust"),
            "`rs` is rust"
        );
        assert!(joined(&painted("ts", "const x = 1;\n")).contains("┌─ typescript"));
        assert!(
            joined(&painted("sh", "echo hi\n")).contains("┌─ bash"),
            "`sh` is bash"
        );
        // A language with no grammar keeps the fence's own word, uncoloured —
        // naming a language we are not colouring is honest, inventing one is
        // not.
        let out = painted("brainfuck", "+[->+<]\n");
        assert!(!syntax(&out), "invented a grammar: {out:?}");
        assert_eq!(joined(&out), "┌─ brainfuck\n│ +[->+<]\n└─");
    }

    /// A fence that names no language renders a rule with **no label in it** —
    /// `┌─` and `└─`, the frame the reader needs and nothing the author did not
    /// write. (`3c5540d` in leticl, R51 item 12.)
    #[test]
    fn a_bare_fence_draws_a_rule_with_no_label_in_it() {
        let out = painted("", "fn main() {}\n");
        assert_eq!(joined(&out), "┌─\n│ fn main() {}\n└─");
        assert_eq!(out[0].spans[0].style.top(), Role::Faint);
    }

    /// **Structure rather than shape.** These are the cases letibot's
    /// hand-written lexer got wrong, and each is a fact about the code that was
    /// deleted rather than a guess: its quote set included `'`, its type test
    /// was `word.starts_with(uppercase)`, and its function test was "a `(`
    /// follows the word".
    #[test]
    fn what_the_heuristics_got_wrong_is_right_now() {
        // **A Rust lifetime opened a string literal.** The grammar knows a
        // lifetime from a character literal, and `str` is a type.
        let out = painted("rust", "fn f<'a>(x: &'a str) -> &'a str { x }\n");
        assert!(
            span_of(&out, "a")
                .iter()
                .any(|s| s.style.top() == Role::TypeName),
            "the lifetime is not a type: {out:?}"
        );
        assert!(
            span_of(&out, "str")
                .iter()
                .any(|s| s.style.top() == Role::TypeName),
            "`str` is not a type: {out:?}"
        );
        assert!(
            !has_role(&out, Role::StringLit),
            "something was painted as a string in a signature with none: {out:?}"
        );

        // A capitalised Go variable is not a type.
        let out = painted("go", "func f() {\n\tX := 1\n\t_ = X\n}\n");
        assert!(
            !has_role(&out, Role::TypeName),
            "`X` was called a type: {out:?}"
        );

        // A macro is a function though only `!` follows it.
        let out = painted("rust", "println!(\"hi\");\n");
        assert!(
            has_role(&out, Role::FuncName),
            "`println!` is not a function: {out:?}"
        );

        // A Python decorator is a function. The `@` and the name are separate
        // captures, both a function; a host prints them as two runs.
        let out = painted("python", "@decorator\ndef f():\n    pass\n");
        let row = out
            .iter()
            .find(|l| l.spans.iter().any(|s| s.content.contains("decorator")))
            .expect("the decorator row");
        assert_eq!(Line::plain(row), "│ @decorator", "{out:?}");
        assert!(
            row.spans
                .iter()
                .filter(|s| s.content != "│ ")
                .all(|s| s.style.top() == Role::FuncName),
            "not a function: {out:?}"
        );
    }

    /// A block comment closing lines later is a comment, which the old lexer
    /// needed a carried state for and the grammar simply knows.
    #[test]
    fn a_construct_spanning_lines_keeps_its_colour() {
        let out = painted("rust", "/* one\ntwo\nthree */\nlet x = 1;\n");
        for (i, l) in out.iter().enumerate().skip(1).take(3) {
            assert!(
                l.spans.iter().any(|s| s.style.top() == Role::Comment),
                "line {i} lost its colour: {l:?}"
            );
        }
        // And a multi-line string.
        let out = joined(&painted("rust", "let s = r#\"one\ntwo\";\n"));
        assert!(out.contains("one"), "{out:?}");
        assert!(out.contains("two"), "{out:?}");
    }
}

/// A citation is drawn with its file's line numbers and coloured by the file:
/// the fence label `path:N-M` (a note after it kept in the header), each line
/// numbered from `N`, the gutter as wide as the last number. An ordinary
/// fence keeps its plain gutter.
#[test]
fn a_citation_numbers_its_lines_as_the_file_does() {
    let md = "```flow/pgdump_schema.go:98-101 · changed since the reply\nfunc a() {\n\treturn\n}\n// end\n```\n";
    let blocks = lex(md);
    let rows = text(&render_blocks(&blocks, 80, &opts()));
    assert_eq!(
        rows,
        vec![
            "┌─ flow/pgdump_schema.go:98-101 · changed since the reply",
            "│  98  func a() {",
            "│  99      return",
            "│ 100  }",
            "│ 101  // end",
            "└─",
        ]
    );
    assert!(
        has_role(&render_blocks(&blocks, 80, &opts()), Role::Keyword),
        "coloured as Go, by the file's extension"
    );
    let empty = text(&render_blocks(&lex("```a/b.go:5-9\n```\n"), 80, &opts()));
    assert!(
        empty
            .iter()
            .all(|r| !r.contains('5') || r.starts_with("┌─")),
        "an unfilled citation numbers nothing: {empty:?}"
    );
    assert_eq!(citation("src/main.rs:7"), Some(("src/main.rs", 7)));
    assert_eq!(citation("rust:2"), None, "a language, not a file");
    assert_eq!(citation("a.go:9-3"), None);
    let plain = text(&render_blocks(
        &lex("```rust\nfn x() {}\n```\n"),
        80,
        &opts(),
    ));
    assert_eq!(plain, vec!["┌─ rust", "│ fn x() {}", "└─"]);
}

/// A fence a model put after prose is a block, and its info string is the
/// block's title. The shape: `— ```path:60-97` with the closing delimiter on
/// the next line — reading the label as text let the closing delimiter open
/// a block that never closed. Three things asserted together because they
/// were one defect: the prose before the fence is prose, the fence is a
/// block labelled with the path, and the paragraph after it is a paragraph
/// again.
#[test]
fn a_fence_after_prose_is_a_block_labelled_with_its_info_string() {
    let md = "— ```/Users/dead/Projects/firecode/firecode/scripts/vsock-exec.py:60-97\n```\n\n\
              **The smoking gun**\n";
    let lines = render_blocks(&lex(md), 80, &opts());
    assert_eq!(
        text(&lines),
        vec![
            "—",
            "",
            "┌─ /Users/dead/Projects/firecode/firecode/scripts/vsock-exec.py:60-97",
            "└─",
            "",
            "The smoking gun",
        ]
    );
    assert!(
        spans(&lines).all(|s| !s.content.contains('`')),
        "no row may carry a delimiter: {:?}",
        text(&lines)
    );
    assert!(
        spans(&lines)
            .any(|s| s.content == "The smoking gun" && s.style.attrs.contains(Attrs::BOLD)),
        "the paragraph after the fence is parsed: {:?}",
        text(&lines)
    );
}

/// A fence glued to a word's punctuation is still a fence: `code:```rust`
/// swallowed the same paragraphs. `a```b` is inline code glued to its
/// sentence, and a fence would have to eat the sentence to read it.
#[test]
fn a_fence_glued_to_punctuation_is_still_a_fence() {
    let rows = text(&render_blocks(
        &lex("Here is the code:```rust\nfn x() {}\n```\n\n**done**\n"),
        80,
        &opts(),
    ));
    assert_eq!(
        rows,
        vec![
            "Here is the code:",
            "",
            "┌─ rust",
            "│ fn x() {}",
            "└─",
            "",
            "done",
        ]
    );
    assert_eq!(
        text(&render_blocks(&lex("a```b\n"), 80, &opts())),
        vec!["a```b"]
    );
}

/// A fence's lines are rows, one for one: `N` lines in, `N` rows out — a
/// code block may not do to its lines what a paragraph does to its, and the
/// block is drawn as a block so a reader can see where the code starts and
/// stops.
#[test]
fn a_fences_lines_are_rows_and_are_never_joined() {
    let md = "— ```\n\
              ps -eo pid,etime,stat,args | grep base64   →   (nothing)\n\
              cat /proc/loadavg                          →   0.00 0.00 0.04 1/122\n\
              ```\n";
    let rows = text(&render_blocks(&lex(md), 80, &opts()));
    assert_eq!(
        rows,
        vec![
            "—",
            "",
            "┌─",
            "│ ps -eo pid,etime,stat,args | grep base64   →   (nothing)",
            "│ cat /proc/loadavg                          →   0.00 0.00 0.04 1/122",
            "└─",
        ]
    );
}

/// A malformed fence does not poison what follows: after the block closed,
/// `**bold**` was drawn with its asterisks because the text was still
/// inside the block. Everything inline and block-level after the fence
/// behaves as in a document that never held one.
#[test]
fn a_paragraph_after_a_malformed_fence_parses_again() {
    let md = "— ```\n\
              ps -eo pid,etime,stat,args | grep base64   →   (nothing)\n\
              cat /proc/loadavg                          →   0.00 0.00 0.04 1/122\n\
              ```\n\n\
              **So the failure mode is a symmetric deadlock, not a lost byte.**\n\n\
              _italic_, `code` and\n\n\
              - a bullet\n";
    let lines = render_blocks(&lex(md), 80, &opts());
    let rows = text(&lines);
    assert!(
        rows.contains(&"So the failure mode is a symmetric deadlock, not a lost byte.".into()),
        "the bold paragraph is not text: {rows:?}"
    );
    assert!(
        spans(&lines).any(|s| s.content.starts_with("So the failure") && s.style.attrs.contains(Attrs::BOLD)),
        "the bold paragraph is bold: {rows:?}"
    );
    assert!(
        spans(&lines).any(|s| s.content == "italic" && s.style.attrs.contains(Attrs::ITALIC)),
        "italic after the fence: {rows:?}"
    );
    assert!(
        spans(&lines).any(|s| s.content == "code" && s.style.top() == Role::Code),
        "inline code after the fence: {rows:?}"
    );
    assert!(
        rows.contains(&"· a bullet".into()),
        "a list after the fence: {rows:?}"
    );
    assert!(
        spans(&lines).all(|s| !s.content.contains('*')),
        "no asterisk reaches the screen: {rows:?}"
    );
}

/// A title is a label and never a delimiter: the label stops at the next
/// run of the fence's own character, and a run as long as the opening one
/// closes the block — which is what an empty citation on one line means.
#[test]
fn an_info_string_never_carries_a_delimiter_into_the_title() {
    for md in [
        "```src/a.rs:3-9```\n",
        "```src/a.rs:3-9`\nthe lines\n```\n",
        "```src/a.rs:3-9 ```\n",
    ] {
        let rows = text(&render_blocks(&lex(md), 80, &opts()));
        assert!(
            rows.iter().all(|r| !r.contains('`')),
            "a delimiter leaked into the output: {rows:?}"
        );
        assert!(
            rows.iter().any(|r| r == "┌─ src/a.rs:3-9"),
            "the label is the path: {rows:?}"
        );
    }
    // A line that carries a second run after prose is an inline code span, not a fence.
    assert_eq!(
        text(&render_blocks(
            &lex("Run ```echo hi``` now.\n"),
            80,
            &opts()
        )),
        vec!["Run echo hi now."]
    );
}

/// A markdown link's label links to its destination: the label carries the
/// URL for the emitter's OSC 8, and the text beside it carries none.
#[test]
fn a_links_label_carries_its_destination() {
    let md = "Fixed in [PR #212](https://github.com/stroppy-io/stroppy/pull/212) today.\n";
    let lines = render_blocks(&lex(md), 80, &opts());
    assert_eq!(text(&lines), vec!["Fixed in PR #212 today."]);
    let linked: Vec<(&str, Option<&str>)> = spans(&lines)
        .filter(|s| !s.content.trim().is_empty())
        .map(|s| (s.content.as_str(), s.style.link.as_deref()))
        .collect();
    assert!(
        linked.contains(&(
            "PR #212",
            Some("https://github.com/stroppy-io/stroppy/pull/212")
        )),
        "{linked:?}"
    );
    assert!(
        linked
            .iter()
            .any(|(t, l)| t.contains("Fixed in") && l.is_none()),
        "{linked:?}"
    );
}
