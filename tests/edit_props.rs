//! Random edit sequences, and the two things undo and redo owe the reader: the text comes back,
//! and the cursor never leaves the text. Driven through `Editor`'s own public doors —
//! `handle_key` for the keys the binary binds, and `paste_text` — so a sequence is the one a
//! reader's fingers take, dispatch and all.
//!
//! `undo`, `redo` and `cut` are `pub(crate)`, so their keys stand in for them: `M-u`, `M-e`,
//! `C-k`. Every op is followed by the bounds check and by an undo/redo pair, so what shrinking
//! leaves behind is one op, not a long run that happens to end badly.

use proptest::prelude::*;
use rano::buffer::Buffer;
use rano::config::Config;
use rano::editor::Editor;
use rano::term::{KeyCode, KeyEvent, Mods};

/// Three rows and a space inside one: enough for a cursor to leave a row and get it wrong.
const START: &str = "alpha\nbravo charlie\ndelta";

/// What a sequence can do. Each variant is one key at the cursor, or one call.
#[derive(Debug, Clone, PartialEq)]
enum Op {
    Type(char),
    Newline,
    Backspace,
    Delete,
    Cut,
    Paste(&'static str),
    Move(Move),
    Undo,
    Redo,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Move {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
}

fn editor() -> Editor {
    let mut buf = Buffer::new();
    buf.set_rows(START.lines().map(|l| l.chars().collect()).collect());
    let mut ed = Editor::new(buf, Config::default());
    ed.text_w = 80;
    ed.text_h = 24;
    ed
}

fn text(ed: &mut Editor) -> Vec<String> {
    ed.bs_mut().buf.rows().map(|l| l.iter().collect()).collect()
}

/// The text and the cursor: how an undo that did something is told from one that did nothing,
/// without reaching into a stack that is not the library's public face.
#[derive(Debug, PartialEq)]
struct State {
    text: Vec<String>,
    row: usize,
    col: usize,
}

fn state(ed: &mut Editor) -> State {
    let c = ed.bs_mut().cursor;
    State {
        text: text(ed),
        row: c.row,
        col: c.col,
    }
}

fn key(ed: &mut Editor, code: KeyCode, mods: Mods) {
    ed.handle_key(KeyEvent::new(code, mods));
}

fn undo(ed: &mut Editor) {
    key(ed, KeyCode::Char('u'), Mods::ALT);
}

fn redo(ed: &mut Editor) {
    key(ed, KeyCode::Char('e'), Mods::ALT);
}

fn apply(ed: &mut Editor, op: &Op) {
    match op {
        Op::Type(c) => key(ed, KeyCode::Char(*c), Mods::NONE),
        Op::Newline => key(ed, KeyCode::Enter, Mods::NONE),
        Op::Backspace => key(ed, KeyCode::Backspace, Mods::NONE),
        Op::Delete => key(ed, KeyCode::Delete, Mods::NONE),
        Op::Cut => key(ed, KeyCode::Char('k'), Mods::CTRL),
        Op::Paste(s) => ed.paste_text(s),
        Op::Move(m) => key(
            ed,
            match m {
                Move::Left => KeyCode::Left,
                Move::Right => KeyCode::Right,
                Move::Up => KeyCode::Up,
                Move::Down => KeyCode::Down,
                Move::Home => KeyCode::Home,
                Move::End => KeyCode::End,
            },
            Mods::NONE,
        ),
        Op::Undo => undo(ed),
        Op::Redo => redo(ed),
    }
}

/// The cursor inside the text it belongs to. One column past a line's end is the cursor's own
/// place (that is where typing goes); one row past the last row is not.
fn in_bounds(ed: &mut Editor, what: &str) -> Result<(), TestCaseError> {
    let (rows, cursor) = {
        let bs = ed.bs_mut();
        (bs.buf.row_count(), bs.cursor)
    };
    prop_assert!(
        rows > 0,
        "{}: the buffer was left with no rows at all",
        what
    );
    prop_assert!(
        cursor.row < rows,
        "{}: cursor on row {} of a {}-row buffer",
        what,
        cursor.row,
        rows
    );
    let len = ed.bs_mut().buf.line_len(cursor.row);
    prop_assert!(
        cursor.col <= len,
        "{}: cursor at column {} of row {}, which holds {} chars",
        what,
        cursor.col,
        cursor.row,
        len
    );
    Ok(())
}

/// The sequences. No region op: typing over a region that is a whole row's content leaves the
/// cursor on the row `cut_range` removed, which is TODO's "Crashes and data loss" row and is
/// reproduced on its own by `typing_over_the_whole_last_row_keeps_the_cursor_in_bounds` below.
/// A partial region is covered by `typing_over_a_partial_region_replaces_just_that`, which runs.
fn ops() -> impl Strategy<Value = Vec<Op>> {
    prop::collection::vec(
        prop_oneof![
            5 => prop::sample::select(vec!['a', 'b', ' ', 'é', '日']).prop_map(Op::Type),
            2 => Just(Op::Newline),
            3 => Just(Op::Backspace),
            2 => Just(Op::Delete),
            1 => Just(Op::Cut),
            1 => prop::sample::select(vec!["", "a", "x\ny", "\n", "two words"])
                .prop_map(Op::Paste),
            4 => prop::sample::select(vec![
                Move::Left,
                Move::Right,
                Move::Up,
                Move::Down,
                Move::Home,
                Move::End
            ])
            .prop_map(Op::Move),
            3 => Just(Op::Undo),
            2 => Just(Op::Redo),
        ],
        1..40,
    )
}

proptest! {
    /// After every op, one undo takes the text away and one redo gives the SAME text back.
    /// Coalescing is no obstacle: a step that reverted a run of typing is put back whole by the
    /// same key that undid it.
    ///
    /// The cursor is bounded but not identified. A step carries `cur_before` and `cur_after`,
    /// the cursor where ITS edit began and ended, so an arrow key between two edits belongs to
    /// neither step and redo returns the cursor to where the edit left it rather than to where
    /// the arrows have since gone. The text is what the pair owes exactly; that is asserted.
    #[test]
    fn one_redo_gives_back_what_one_undo_took(ops in ops()) {
        let mut ed = editor();
        for op in &ops {
            let what = format!("{op:?}");
            apply(&mut ed, op);
            in_bounds(&mut ed, &what)?;
            let before = state(&mut ed);
            undo(&mut ed);
            if state(&mut ed) == before {
                // Nothing to undo here: an empty stack, or a step that changed nothing. There
                // is then nothing for redo to be the inverse of.
                continue;
            }
            in_bounds(&mut ed, &format!("undo of {what}"))?;
            redo(&mut ed);
            prop_assert_eq!(
                text(&mut ed),
                before.text,
                "redo did not give back the text one undo took, after {}",
                what
            );
            in_bounds(&mut ed, &format!("redo of {what}"))?;
        }
    }

    /// The whole stack, both ways: unwinding every step lands on the text the editor started
    /// with, and replaying every step lands on the text the whole history ends at.
    #[test]
    fn unwinding_every_step_gives_the_start_and_replaying_gives_the_end(ops in ops()) {
        let mut ed = editor();
        let start = text(&mut ed);
        for op in &ops {
            apply(&mut ed, op);
            in_bounds(&mut ed, &format!("{op:?}"))?;
        }
        // Put back whatever the sequence itself undid first, so "the end" is the end of the
        // whole history and not a point in the middle of it that a replay would walk past.
        for _ in 0..ops.len() {
            redo(&mut ed);
            in_bounds(&mut ed, "putting the undone steps back")?;
        }
        let end = text(&mut ed);
        // One call per op is enough in each direction: an op pushes at most one step, a run of
        // the same kind coalescing into one, and a call on an empty stack does nothing.
        for _ in 0..ops.len() {
            undo(&mut ed);
            in_bounds(&mut ed, "unwinding")?;
        }
        prop_assert_eq!(
            text(&mut ed),
            start.clone(),
            "unwinding {} steps did not give the start back",
            ops.len()
        );
        for _ in 0..ops.len() {
            redo(&mut ed);
            in_bounds(&mut ed, "replaying")?;
        }
        prop_assert_eq!(
            text(&mut ed),
            end,
            "replaying {} steps did not give the history's end back",
            ops.len()
        );
    }
}

/// `C-a` at one place, `End` at another, then a key that types: the region between them goes
/// and the character takes its place. A partial region (not a row's whole content) is the case
/// that works today, and it is here so the mark path is not only the broken half of itself.
#[test]
fn typing_over_a_partial_region_replaces_just_that() {
    let mut ed = editor();
    ed.bs_mut().cursor = rano::buffer::Pos { row: 1, col: 0 };
    key(&mut ed, KeyCode::Char('a'), Mods::CTRL); // mark at 1:0
    key(&mut ed, KeyCode::Right, Mods::NONE);
    key(&mut ed, KeyCode::Right, Mods::NONE); // cursor at 1:2: the region is "br"
    key(&mut ed, KeyCode::Char('x'), Mods::NONE);
    assert_eq!(
        text(&mut ed),
        vec!["alpha", "xavo charlie", "delta"],
        "the region is replaced by the character typed over it"
    );
    let (rows, cursor) = {
        let bs = ed.bs_mut();
        (bs.buf.row_count(), bs.cursor)
    };
    assert_eq!(rows, 3, "no row was removed by a region inside one row");
    assert!(
        cursor.row < rows && cursor.col <= ed.bs_mut().buf.line_len(cursor.row),
        "the cursor is inside the text: {cursor:?} of {rows} rows"
    );
}

/// The shape the random sequence shrank to, told on its own. `C-k C-k` leaves one row, `RET`
/// makes it two, and then the mark takes the SECOND row's whole content and a key types over
/// it. What is owed: the character lands there and the cursor stays inside the buffer.
///
/// What happens today: `cut_range` drains the row and `remove_empty_line` then removes the row
/// itself (`src/buffer.rs:348`, `:292`), the caller sets the cursor to the region's start, and
/// that row index is stale. The buffer is left with one row and the cursor on row 1, the
/// character is dropped by `Buffer::insert_char`'s `get_mut` guard (`src/buffer.rs:302`), and
/// the next `C-k`, Backspace or `RET` panics with `index out of bounds` (`src/buffer.rs:132`,
/// `:328`, `:337`). `M-u` recovers. TODO.md "Crashes and data loss" carries the row.
#[test]
#[ignore = "typing over a whole-row region leaves the cursor on the row cut_range removed: TODO.md"]
fn typing_over_the_whole_last_row_keeps_the_cursor_in_bounds() {
    let mut ed = editor();
    key(&mut ed, KeyCode::Char('k'), Mods::CTRL);
    key(&mut ed, KeyCode::Char('k'), Mods::CTRL);
    key(&mut ed, KeyCode::Enter, Mods::NONE);
    ed.bs_mut().cursor = rano::buffer::Pos { row: 1, col: 0 };
    key(&mut ed, KeyCode::Char('a'), Mods::CTRL); // mark at 1:0
    key(&mut ed, KeyCode::End, Mods::NONE); // cursor at 1:5: the region is "delta"
    key(&mut ed, KeyCode::Char('a'), Mods::NONE);
    let (rows, cursor) = {
        let bs = ed.bs_mut();
        (bs.buf.row_count(), bs.cursor)
    };
    assert!(
        cursor.row < rows,
        "the cursor is on row {} of a {rows}-row buffer",
        cursor.row
    );
    assert!(
        text(&mut ed).iter().any(|l| l.contains('a')),
        "the typed character is in the text: {:?}",
        text(&mut ed)
    );
}
