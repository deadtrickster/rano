//! The editor's behaviour tests: keys in, buffer and screen out.

use crate::BufferState;
use crate::buffer::Buffer;
use crate::buffer::Pos;
use crate::config;
use crate::editor::Editor;
use crate::editor::{DefBack, Flash};
use crate::prompt::{PromptKind, complete_path, expand_tilde};
use crate::render::Style;
use crate::style::Role;
use crate::term::{KeyCode, KeyEvent, Mods, MouseButton, MouseEvent, MouseKind};
use crate::{editor, lsp, ui};
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn test_ed(text: &str) -> Editor {
    let mut buf = Buffer::new();
    buf.set_rows(text.lines().map(|l| l.chars().collect()).collect());
    if buf.rows_is_empty() {
        buf.push_row(Vec::new());
    }
    let mut ed = Editor::new(buf, config::Config::default());
    ed.text_w = 80;
    ed.text_h = 24;
    ed
}

fn press(ed: &mut Editor, code: KeyCode, mods: Mods) {
    ed.handle_key(KeyEvent::new(code, mods));
}

fn me(kind: MouseKind, row: u16, col: u16) -> MouseEvent {
    MouseEvent {
        kind,
        x: col,
        y: row,
        mods: Mods::NONE,
    }
}

fn lines(ed: &Editor) -> Vec<String> {
    ed.bs().buf.rows().map(|l| l.iter().collect()).collect()
}

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn temp_dir(tag: &str) -> TempDir {
    let d = std::env::temp_dir().join(format!(
        "rano_ed_{}_{}_{:?}",
        tag,
        std::process::id(),
        std::time::Instant::now()
    ));
    fs::create_dir_all(&d).unwrap();
    TempDir(d)
}

#[test]
fn move_left_bol_clamps_to_prev_row_end() {
    let mut ed = test_ed("ab\ncdef");
    ed.bs_mut().cursor = Pos { row: 1, col: 0 };
    press(&mut ed, KeyCode::Left, Mods::NONE);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 2 });
    press(&mut ed, KeyCode::Backspace, Mods::NONE);
    assert_eq!(lines(&ed), vec!["a", "cdef"]);
}

#[test]
fn prompt_multibyte_backspace_no_panic() {
    let mut ed = test_ed("");
    press(&mut ed, KeyCode::Char('f'), Mods::CTRL);
    assert!(ed.prompt.is_some());
    press(&mut ed, KeyCode::Char('é'), Mods::NONE);
    press(&mut ed, KeyCode::Char('a'), Mods::NONE);
    press(&mut ed, KeyCode::Backspace, Mods::NONE);
    let p = ed.prompt.as_ref().unwrap();
    assert_eq!(p.text, "é");
    assert_eq!(p.cursor, 1);
}

#[test]
fn prompt_multibyte_insert_no_panic() {
    let mut ed = test_ed("");
    press(&mut ed, KeyCode::Char('f'), Mods::CTRL);
    press(&mut ed, KeyCode::Char('é'), Mods::NONE);
    press(&mut ed, KeyCode::Char('x'), Mods::NONE);
    let p = ed.prompt.as_ref().unwrap();
    assert_eq!(p.text, "éx");
    assert_eq!(p.cursor, 2);
}

#[test]
fn prompt_mid_string_multibyte_edit() {
    let mut ed = test_ed("");
    press(&mut ed, KeyCode::Char('f'), Mods::CTRL);
    press(&mut ed, KeyCode::Char('é'), Mods::NONE);
    press(&mut ed, KeyCode::Char('a'), Mods::NONE);
    press(&mut ed, KeyCode::Left, Mods::NONE);
    press(&mut ed, KeyCode::Char('x'), Mods::NONE);
    let p = ed.prompt.as_ref().unwrap();
    assert_eq!(p.text, "éxa");
    assert_eq!(p.cursor, 2);
}

#[test]
fn prompt_ascii_edit_still_works() {
    let mut ed = test_ed("");
    press(&mut ed, KeyCode::Char('f'), Mods::CTRL);
    for c in ['a', 'b', 'c'] {
        press(&mut ed, KeyCode::Char(c), Mods::NONE);
    }
    press(&mut ed, KeyCode::Backspace, Mods::NONE);
    press(&mut ed, KeyCode::Left, Mods::NONE);
    press(&mut ed, KeyCode::Char('x'), Mods::NONE);
    let p = ed.prompt.as_ref().unwrap();
    assert_eq!(p.text, "axb");
    assert_eq!(p.cursor, 2);
    assert!(ed.prompt.is_some());
}

#[test]
fn show_loc_expires() {
    let mut ed = test_ed("hi");
    press(&mut ed, KeyCode::Char('c'), Mods::CTRL);
    assert_eq!(ed.status_text(), Some("Line 1, Col 1".to_string()));
    ed.loc_until = Some(Instant::now() - Duration::from_secs(1));
    ed.tick_status();
    assert_eq!(ed.status_text(), None);
}

#[test]
fn goto_still_shows_loc() {
    let mut ed = test_ed("a\nb\nc");
    press(&mut ed, KeyCode::Char('7'), Mods::CTRL);
    press(&mut ed, KeyCode::Char('3'), Mods::NONE);
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(ed.bs().cursor, Pos { row: 2, col: 0 });
    let st = ed.status_text().unwrap();
    assert!(st.contains("Line 3"), "status: {st}");
}

#[test]
fn prompt_reopen_multibyte_query_cursor_ok() {
    // ^F re-opens the prompt only after a search that found nothing; the cursor
    // is a char index, so a byte length would start past EOL.
    let mut ed = test_ed("abc");
    press(&mut ed, KeyCode::Char('f'), Mods::CTRL);
    for c in "éé".chars() {
        press(&mut ed, KeyCode::Char(c), Mods::NONE);
    }
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(ed.bs().search.query, "éé");
    press(&mut ed, KeyCode::Char('f'), Mods::CTRL);
    let p = ed.prompt.as_ref().unwrap();
    assert_eq!(p.text, "éé");
    assert_eq!(p.cursor, 2);
}

#[test]
fn sort_lines_case_insensitive_and_region() {
    let mut ed = test_ed("b\nA\nc\na\nB");
    press(&mut ed, KeyCode::Char('a'), Mods::ALT);
    press(&mut ed, KeyCode::Down, Mods::NONE);
    press(&mut ed, KeyCode::Down, Mods::NONE);
    press(&mut ed, KeyCode::F(9), Mods::NONE);
    assert_eq!(lines(&ed), vec!["A", "b", "c", "a", "B"]);
    assert!(ed.bs().mark.is_none());
    let mut ed = test_ed("B\na\nA\nb");
    press(&mut ed, KeyCode::F(9), Mods::NONE);
    assert_eq!(lines(&ed), vec!["a", "A", "B", "b"]);
}

/// A selection that cuts a row is not a selection of that row: the rows at the ends move
/// only when the selection covers them from column 0 to their end.
#[test]
fn sort_lines_sorts_only_the_rows_it_covers_whole() {
    let mut ed = test_ed("d\nc\nb\na");
    ed.bs_mut().mark = Some(Pos { row: 0, col: 1 });
    ed.bs_mut().cursor = Pos { row: 3, col: 1 };
    ed.sort_lines();
    assert_eq!(lines(&ed), vec!["d", "a", "b", "c"]);
}

/// A caret at column 0 holds nothing of the row it sits on, so that row stays where it is.
#[test]
fn sort_lines_leaves_the_row_the_selection_only_touches() {
    let mut ed = test_ed("c\nb\na");
    ed.bs_mut().mark = Some(Pos { row: 0, col: 0 });
    ed.bs_mut().cursor = Pos { row: 2, col: 0 };
    ed.sort_lines();
    assert_eq!(lines(&ed), vec!["b", "c", "a"]);
}

/// The other end of the same rule: the selection end is exclusive, so a caret inside a
/// row leaves that row unselected at the trailing end too. `cc`/`bb`/`aa` marked from
/// `0:0` to `2:1` covers the first two rows, and `aa` stays where it is rather than
/// moving to the top with its unselected tail behind it.
#[test]
fn sort_lines_leaves_the_row_the_selection_ends_inside() {
    let mut ed = test_ed("cc\nbb\naa");
    ed.bs_mut().mark = Some(Pos { row: 0, col: 0 });
    ed.bs_mut().cursor = Pos { row: 2, col: 1 };
    ed.sort_lines();
    assert_eq!(lines(&ed), vec!["bb", "cc", "aa"]);
}

/// A selection inside one row covers no whole row, so nothing moves, no undo step is
/// opened, and the line says so rather than pretending.
#[test]
fn sort_lines_with_no_whole_row_says_so_and_moves_nothing() {
    let mut ed = test_ed("b\na");
    ed.bs_mut().mark = Some(Pos { row: 0, col: 0 });
    ed.bs_mut().cursor = Pos { row: 0, col: 1 };
    ed.sort_lines();
    assert_eq!(lines(&ed), vec!["b", "a"], "nothing moved");
    let st = ed.status_text().unwrap();
    assert!(st.contains("Nothing to sort"), "status: {st}");
}

/// On a bracket, its mate.
#[test]
fn match_bracket_from_a_bracket_goes_to_its_mate() {
    let mut ed = test_ed("fn f(a) { g(b + c); }");
    ed.bs_mut().cursor = Pos { row: 0, col: 8 };
    ed.match_bracket();
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 20 });
}

/// Not on a bracket: the opening bracket of the innermost pair still around the caret,
/// which is the block the reader is standing in. The old key looked ahead five chars and
/// found nothing here.
#[test]
fn match_bracket_from_inside_goes_to_the_innermost_opening_bracket() {
    let mut ed = test_ed("fn f(a) { g(b + c); }");
    // `b` sits inside `(` at 11, which sits inside `{` at 8.
    ed.bs_mut().cursor = Pos { row: 0, col: 12 };
    ed.match_bracket();
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 11 });
}

/// A `}` inside a comment is not the end of the block: the walk skips what the parse says
/// is a comment and lands on the real one.
#[test]
fn match_bracket_walks_past_a_bracket_in_a_comment() {
    let mut ed = named_ed("fn f() {\n    // }\n}\n", "t.rs");
    ed.ensure_highlight();
    ed.bs_mut().cursor = Pos { row: 0, col: 7 };
    ed.match_bracket();
    assert_eq!(ed.bs().cursor, Pos { row: 2, col: 0 });
}

/// A bracket inside a string is text. With the caret on it there is nothing to match and
/// no pair around it, so the key says so rather than pairing two characters that have
/// nothing to do with each other.
#[test]
fn match_bracket_ignores_a_bracket_inside_a_string() {
    let text = "let s = \"(no)\";\nlet t = (1);\n";
    let col = text.find('(').expect("the fixture has one");
    let mut ed = named_ed(text, "t.rs");
    ed.ensure_highlight();
    ed.bs_mut().cursor = Pos { row: 0, col };
    ed.match_bracket();
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 0, col },
        "the caret stays on the bracket that is text"
    );
    let st = ed.status_text().unwrap();
    assert!(st.contains("No matching bracket"), "status: {st}");
}

#[test]
fn save_preserves_crlf() {
    let d = temp_dir("crlf");
    let src = d.0.join("in.txt");
    fs::write(&src, "a\r\nb\r\n").unwrap();
    let buf = Buffer::from_file(&src).unwrap();
    assert!(buf.crlf);
    let mut ed = Editor::new(buf, config::Config::default());
    let out = d.0.join("out.txt");
    ed.save_to(out.clone());
    let bytes = fs::read(&out).unwrap();
    assert_eq!(bytes, b"a\r\nb\r\n");
    assert!(!ed.bs().buf.modified);
    assert_eq!(ed.bs().buf.name, Some(out));
}

#[test]
fn a_save_keeps_the_files_mode() {
    use std::os::unix::fs::PermissionsExt;
    let d = temp_dir("save_mode");
    let f = d.0.join("run.sh");
    fs::write(&f, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&f, fs::Permissions::from_mode(0o750)).unwrap();
    let mut ed = Editor::new(Buffer::from_file(&f).unwrap(), config::Config::default());
    press_text(&mut ed, "X");
    ed.save_to(f.clone());
    assert_eq!(fs::read(&f).unwrap(), b"X#!/bin/sh\n");
    let mode = fs::metadata(&f).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o750, "the mode survives the rename");
}

/// A directory nobody can write into, unless this runs as root (which writes anyway).
fn read_only_dir(d: &TempDir) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&d.0, fs::Permissions::from_mode(0o555)).unwrap();
    let root = fs::write(d.0.join("probe"), b"x").is_ok();
    if root {
        let _ = fs::remove_file(d.0.join("probe"));
        fs::set_permissions(&d.0, fs::Permissions::from_mode(0o755)).unwrap();
    }
    !root
}

#[test]
fn a_writable_file_in_a_read_only_directory_still_saves() {
    use std::os::unix::fs::PermissionsExt;
    let d = temp_dir("save_ro_dir");
    let f = d.0.join("f.txt");
    fs::write(&f, "one\ntwo\n").unwrap();
    let mut ed = Editor::new(Buffer::from_file(&f).unwrap(), config::Config::default());
    press_text(&mut ed, "X");
    if !read_only_dir(&d) {
        return;
    }
    ed.save_to(f.clone());
    fs::set_permissions(&d.0, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(fs::read(&f).unwrap(), b"Xone\ntwo\n", "written in place");
    assert!(!ed.bs().buf.modified, "saved");
}

#[test]
fn a_failed_save_leaves_the_file_and_no_temp_behind() {
    use std::os::unix::fs::PermissionsExt;
    let d = temp_dir("save_readonly");
    let f = d.0.join("f.txt");
    fs::write(&f, "one\ntwo\n").unwrap();
    let mut ed = Editor::new(Buffer::from_file(&f).unwrap(), config::Config::default());
    press_text(&mut ed, "X");
    fs::set_permissions(&f, fs::Permissions::from_mode(0o444)).unwrap();
    if !read_only_dir(&d) {
        return;
    }
    ed.save_to(f.clone());
    fs::set_permissions(&d.0, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        fs::read(&f).unwrap(),
        b"one\ntwo\n",
        "the original is intact"
    );
    let left: Vec<_> = fs::read_dir(&d.0)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left.len(), 1, "no temp file left behind: {left:?}");
    assert!(ed.bs().buf.modified, "still unsaved");
}

#[test]
fn a_save_through_a_symlink_keeps_the_link() {
    let d = temp_dir("save_symlink");
    let real = d.0.join("real.txt");
    fs::write(&real, "one\n").unwrap();
    let link = d.0.join("link.txt");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let mut ed = Editor::new(Buffer::from_file(&link).unwrap(), config::Config::default());
    press_text(&mut ed, "X");
    ed.save_to(link.clone());
    assert_eq!(
        fs::read(&real).unwrap(),
        b"Xone\n",
        "the bytes went through"
    );
    let meta = fs::symlink_metadata(&link).unwrap();
    assert!(meta.file_type().is_symlink(), "the link is still a link");
}

/// A file read into an editor, then rewritten on disk behind its back.
fn externally_changed(tag: &str) -> (TempDir, PathBuf, Editor) {
    let d = temp_dir(tag);
    let f = d.0.join("f.txt");
    fs::write(&f, "one\ntwo\n").unwrap();
    let mut ed = Editor::new(Buffer::from_file(&f).unwrap(), config::Config::default());
    press_text(&mut ed, "X");
    fs::write(&f, "one\ntwo\nthree from elsewhere\n").unwrap();
    (d, f, ed)
}

fn prompt_kind(ed: &Editor) -> Option<PromptKind> {
    ed.prompt.as_ref().map(|p| p.kind)
}

#[test]
fn save_of_an_unchanged_file_does_not_ask() {
    let d = temp_dir("ext_same");
    let f = d.0.join("f.txt");
    fs::write(&f, "one\n").unwrap();
    let mut ed = Editor::new(Buffer::from_file(&f).unwrap(), config::Config::default());
    press_text(&mut ed, "X");
    // ^O on the buffer's own file is a save, not "File exists".
    ed.do_write(f.display().to_string());
    assert_eq!(prompt_kind(&ed), None);
    assert_eq!(fs::read_to_string(&f).unwrap(), "Xone\n");
}

#[test]
fn save_asks_when_the_file_changed_on_disk() {
    let (_d, f, mut ed) = externally_changed("ext_ask");
    ed.save_to(f.clone());
    assert_eq!(prompt_kind(&ed), Some(PromptKind::ConfirmExternal));
    assert_eq!(
        fs::read_to_string(&f).unwrap(),
        "one\ntwo\nthree from elsewhere\n"
    );
    // y writes, and the next save is quiet: the stamp is the new file's.
    press(&mut ed, KeyCode::Char('y'), Mods::NONE);
    assert_eq!(fs::read_to_string(&f).unwrap(), "Xone\ntwo\n");
    press_text(&mut ed, "Y");
    ed.save_to(f.clone());
    assert_eq!(prompt_kind(&ed), None);
    assert_eq!(fs::read_to_string(&f).unwrap(), "XYone\ntwo\n");
}

#[test]
fn no_to_the_external_change_keeps_the_file_and_disarms_quit() {
    let (_d, f, mut ed) = externally_changed("ext_no");
    press(&mut ed, KeyCode::Char('x'), Mods::CTRL);
    press(&mut ed, KeyCode::Char('y'), Mods::NONE);
    assert_eq!(prompt_kind(&ed), Some(PromptKind::ConfirmExternal));
    press(&mut ed, KeyCode::Char('n'), Mods::NONE);
    assert!(!ed.quit);
    assert!(!ed.quit_after_save);
    assert!(ed.bs().buf.modified);
    assert_eq!(
        fs::read_to_string(&f).unwrap(),
        "one\ntwo\nthree from elsewhere\n"
    );
}

#[test]
fn d_shows_the_diff_and_esc_comes_back_to_the_question() {
    let (_d, f, mut ed) = externally_changed("ext_diff");
    ed.text_w = 100;
    ed.text_h = 20;
    ed.save_to(f.clone());
    press(&mut ed, KeyCode::Char('d'), Mods::NONE);
    let text = |ed: &Editor| -> Vec<String> {
        ed.diff_view
            .as_ref()
            .expect("diff view")
            .lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_str()).collect())
            .collect()
    };
    let rows = text(&ed);
    assert!(rows[0].ends_with("f.txt"), "{rows:?}");
    assert!(rows[1].starts_with("@@"), "{rows:?}");
    assert!(rows.contains(&"1 -one".to_string()), "{rows:?}");
    assert!(rows.contains(&"1 +Xone".to_string()), "{rows:?}");
    assert!(
        rows.contains(&"3 -three from elsewhere".to_string()),
        "{rows:?}"
    );
    press(&mut ed, KeyCode::Char('s'), Mods::NONE);
    assert!(ed.diff_split, "the choice is remembered");
    let rows = text(&ed);
    let pair = rows.iter().find(|r| r.contains("Xone")).expect("the pair");
    let (left, right) = pair.split_once('│').expect("two panels");
    assert!(left.contains("- one"), "{pair:?}");
    assert!(right.contains("+ Xone"), "{pair:?}");
    ed.text_w = 60;
    assert!(ed.refresh_diff_view());
    assert!(!ed.refresh_diff_view());
    ed.text_h = 8;
    let buf = ui::Screen::of(&ed, 60, 12);
    let row = |y: u16| -> String { (0..60).map(|x| buf[(x, y)].symbol.clone()).collect() };
    assert!(
        row(0).contains("Save conflict"),
        "the title names the mode: {}",
        row(0)
    );
    assert!((1..9).any(|y| row(y).contains("Xone")));
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert!(ed.diff_view.is_none());
    assert_eq!(prompt_kind(&ed), Some(PromptKind::ConfirmExternal));
    press(&mut ed, KeyCode::Char('d'), Mods::NONE);
    assert!(ed.diff_view.is_some());
    press(&mut ed, KeyCode::Char('y'), Mods::NONE);
    assert!(ed.diff_view.is_none());
    assert_eq!(fs::read_to_string(&f).unwrap(), "Xone\ntwo\n");
}

fn diff_view_text(ed: &Editor) -> Vec<String> {
    ed.diff_view
        .as_ref()
        .expect("diff view")
        .lines
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_str()).collect())
        .collect()
}

#[test]
fn m_p_previews_a_patch_buffer_and_closes_again() {
    let mut ed = test_ed(
        "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -7,3 +7,3 @@\n fn a() {\n-    old();\n+    new();\n }",
    );
    ed.bs_mut().buf.name = Some(PathBuf::from("/tmp/rano_preview.patch"));
    ed.text_w = 100;
    ed.text_h = 20;
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    let rows = diff_view_text(&ed);
    assert!(rows.contains(&"src/a.rs".to_string()), "{rows:?}");
    assert!(rows.contains(&"8 -    old();".to_string()), "{rows:?}");
    assert!(rows.contains(&"8 +    new();".to_string()), "{rows:?}");
    assert!(ed.diff_view.as_ref().unwrap().header().contains("Patch"));
    press(&mut ed, KeyCode::Char('y'), Mods::NONE);
    assert!(ed.diff_view.is_some());
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    assert!(ed.diff_view.is_none());
    assert!(ed.prompt.is_none());
    assert_eq!(lines(&ed)[0], "diff --git a/src/a.rs b/src/a.rs");
}

#[test]
fn m_p_previews_a_markdown_buffer_as_prose() {
    let mut ed = test_ed("# Title\n\nsome **bold** text and `code`\n\n- one\n- two");
    ed.bs_mut().buf.name = Some(PathBuf::from("/tmp/rano_preview.md"));
    ed.text_w = 100;
    ed.text_h = 20;
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    // The prose sits in the text grid, so its rows carry the column's margin: the content is
    // what these assertions are about.
    let rows: Vec<String> = diff_view_text(&ed)
        .into_iter()
        .map(|r| r.trim_start().to_string())
        .collect();
    assert_eq!(rows[0], "# Title", "{rows:?}");
    assert!(
        rows.contains(&"some bold text and code".to_string()),
        "{rows:?}"
    );
    assert!(rows.contains(&"· one".to_string()), "{rows:?}");
    let header = ed.diff_view.as_ref().unwrap().header();
    assert!(header.contains("Markdown /tmp/rano_preview.md"), "{header}");
    press(&mut ed, KeyCode::Char('s'), Mods::NONE);
    assert!(ed.diff_view.is_some());
    assert!(
        ed.status.as_ref().unwrap().text.contains("one column"),
        "{:?}",
        ed.status.as_ref().map(|f| f.text.clone())
    );
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    assert!(ed.diff_view.is_none());
    assert!(ed.prompt.is_none());
    assert_eq!(lines(&ed)[0], "# Title");
}

/// The table preview's rows, trimmed of the text grid's margin: the frame is what
/// these assertions read, and the margin is another preview's business.
fn table_rows(ed: &Editor) -> Vec<String> {
    // The flash is in the failure: a preview that never opened said why, and that is the
    // first thing a reader of a red test needs.
    let flash = ed.status_text().unwrap_or_default();
    let view = ed
        .diff_view
        .as_ref()
        .unwrap_or_else(|| panic!("no table preview opened; the flash said: {flash}"));
    view.lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_str())
                .collect::<String>()
                .trim_start()
                .to_string()
        })
        .collect()
}

fn csv_ed(text: &str) -> Editor {
    let mut ed = test_ed(text);
    ed.bs_mut().buf.name = Some(PathBuf::from("/tmp/rano_preview.csv"));
    ed.text_w = 100;
    ed.text_h = 20;
    ed
}

/// A `.csv` previews as a table: a header over a rule, one row per record, and every
/// column as wide as the widest cell in it.
#[test]
fn a_csv_previews_as_a_table() {
    let mut ed = csv_ed("name,qty\napple,3\npear,12\n");
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    let rows = table_rows(&ed);
    assert_eq!(rows[0], "╔═══════╤═════╗", "{rows:?}");
    assert_eq!(rows[1], "║ name  │ qty ║", "{rows:?}");
    assert_eq!(rows[3], "║ apple │ 3   ║", "{rows:?}");
    assert_eq!(rows[5], "║ pear  │ 12  ║", "{rows:?}");
    assert_eq!(rows[6], "╚═══════╧═════╝", "{rows:?}");
    let header = ed.diff_view.as_ref().unwrap().header();
    assert!(header.contains("Table"), "{header}");
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    assert!(ed.diff_view.is_none(), "M-p closes it again");
    assert_eq!(lines(&ed)[0], "name,qty");
}

/// A comma inside a quoted field is data, not a column break.
#[test]
fn a_csv_quoted_field_with_a_comma_stays_one_cell() {
    let mut ed = csv_ed("a,b\n\"x, y\",z\n");
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    let rows = table_rows(&ed);
    assert_eq!(rows.len(), 5, "one record, one row: {rows:?}");
    assert_eq!(rows[3], "║ x, y │ z ║", "{rows:?}");
}

/// `""` inside a quoted field is one quote, and the field's own quotes are not drawn.
#[test]
fn a_csv_unquotes_an_escaped_quote() {
    let mut ed = csv_ed("a,b\n\"he said \"\"hi\"\"\",z\n");
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    let rows = table_rows(&ed);
    assert_eq!(rows[3], "║ he said \"hi\" │ z ║", "{rows:?}");
}

/// A newline inside a quoted field belongs to the cell: the record stays one row, and
/// the cell grows the row's height instead of starting a new record.
#[test]
fn a_csv_keeps_a_newline_inside_a_quoted_field_in_its_cell() {
    let mut ed = csv_ed("a,b\n\"line one\nline two\",z\n");
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    let rows = table_rows(&ed);
    assert_eq!(rows.len(), 6, "two display lines, one record: {rows:?}");
    assert_eq!(rows[3], "║ line one │ z ║", "{rows:?}");
    assert_eq!(rows[4], "║ line two │   ║", "{rows:?}");
}

/// A table aligned by `chars().count()` is ragged the moment a cell holds CJK: every
/// row must be as wide as the frame's own rule, and the bar between the columns must
/// sit on the same display column in all of them.
#[test]
fn a_csv_table_aligns_a_wide_cjk_cell() {
    let mut ed = csv_ed("name,qty\n日本語,3\n");
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    let rows = table_rows(&ed);
    assert!(rows[3].contains("日本語"), "{rows:?}");
    let rule = crate::width::text::width(&rows[0]);
    for r in &rows {
        assert_eq!(crate::width::text::width(r), rule, "{rows:?}");
    }
    let bar = |r: &str| {
        crate::width::text::width(&r.chars().take_while(|c| *c != '│').collect::<String>())
    };
    // The header and the CJK row hold the same number of characters either side of the bar
    // and the same number of columns neither: the bar can only agree by measuring columns.
    assert_eq!(bar(&rows[1]), bar(&rows[3]), "{rows:?}");
    assert_ne!(
        rows[1].chars().count(),
        rows[3].chars().count(),
        "the pair must disagree in characters: {rows:?}"
    );
    for r in &rows[1..rows.len() - 1] {
        if r.contains('│') {
            assert_eq!(bar(r), bar(&rows[1]), "{rows:?}");
        }
    }
}

/// A `.csv` with no delimiter in it is a listing, not a table: the preview refuses and
/// says so rather than drawing a one-column frame around the text.
#[test]
fn a_csv_that_is_not_a_table_previews_as_text() {
    let mut ed = csv_ed("just prose\nand more prose\n");
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    let flash = ed.status_text().unwrap_or_default();
    assert!(ed.diff_view.is_none(), "{flash}");
    assert!(flash.contains("table"), "the refusal names why: {flash}");
    assert_eq!(lines(&ed)[0], "just prose");
}

/// Rows of different widths are not one table: the preview falls back to the text.
#[test]
fn a_csv_with_ragged_rows_previews_as_text() {
    let mut ed = csv_ed("a,b\n1,2,3\n");
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    let flash = ed.status_text().unwrap_or_default();
    assert!(ed.diff_view.is_none(), "{flash}");
    assert!(flash.contains("table"), "the refusal names why: {flash}");
}

/// A NUL byte means the file is not text, whatever its name says: no table, no panic.
#[test]
fn a_csv_with_a_nul_byte_previews_as_text() {
    let mut ed = csv_ed("a,b\n1,\x00\n");
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    let flash = ed.status_text().unwrap_or_default();
    assert!(ed.diff_view.is_none(), "{flash}");
    assert!(flash.contains("table"), "the refusal names why: {flash}");
}

/// A JSON array of objects is the table: the keys of every object are the columns, in
/// first-seen order, and a key one object lacks is an empty cell.
#[test]
fn a_json_array_of_objects_previews_as_a_table() {
    let mut ed = test_ed(
        "[{\"name\":\"apple\",\"qty\":3},{\"name\":\"pear\",\"qty\":12},{\"name\":\"plum\"}]",
    );
    ed.bs_mut().buf.name = Some(PathBuf::from("/tmp/rano_preview.json"));
    ed.text_w = 100;
    ed.text_h = 20;
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    let rows = table_rows(&ed);
    assert_eq!(rows[1], "║ name  │ qty ║", "{rows:?}");
    assert_eq!(rows[3], "║ apple │ 3   ║", "{rows:?}");
    // The grid's rule between the body rows is why the third record is the seventh row.
    assert_eq!(rows[7], "║ plum  │     ║", "{rows:?}");
}

/// Everything else JSON is not: a truncated array, an array of scalars, an object of
/// arrays, an object, a bare scalar. Each says so rather than drawing a frame.
#[test]
fn a_json_that_is_not_an_array_of_objects_previews_as_text() {
    for (tag, text) in [
        ("truncated", "[{\"a\":1},"),
        ("empty", ""),
        ("empty array", "[]"),
        ("scalars", "[1,2,3]"),
        ("object of arrays", "{\"a\":[1,2],\"b\":[3,4]}"),
        ("object", "{\"a\":1,\"b\":2}"),
        ("scalar", "42"),
    ] {
        let mut ed = test_ed(text);
        ed.bs_mut().buf.name = Some(PathBuf::from("/tmp/rano_preview.json"));
        ed.text_w = 100;
        ed.text_h = 20;
        press(&mut ed, KeyCode::Char('p'), Mods::ALT);
        let flash = ed.status_text().unwrap_or_default();
        assert!(ed.diff_view.is_none(), "{tag}: {flash}");
        assert!(
            flash.contains("table"),
            "{tag}: the refusal names why: {flash}"
        );
    }
}

/// A 200k-record CSV previews a bounded window, not the document: the rows drawn are a
/// constant whatever the file holds, and the last row says the rest is not there.
#[test]
fn a_huge_csv_previews_a_screenful_not_the_document() {
    let mut text = String::from("id,name,qty\n");
    for i in 0..200_000 {
        text.push_str(&format!("{i},name{i},{i}\n"));
    }
    let mut ed = csv_ed(&text);
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    let rows = table_rows(&ed);
    assert!(rows.len() < 2_100, "200k records drew {} rows", rows.len());
    assert!(
        rows.last().unwrap().contains("not drawn"),
        "the view says what is beyond: {:?}",
        rows.last()
    );
    assert!(
        ed.diff_view
            .as_ref()
            .unwrap()
            .header()
            .contains("first 1000 rows"),
        "{}",
        ed.diff_view.as_ref().unwrap().header()
    );
}

/// C-r in a table preview rereads the file it shows, the way it does for markdown: the
/// record that changed on disk appears, the one that went away does not.
#[test]
fn a_table_preview_rereads_the_file_it_shows() {
    let dir = temp_dir("reload_csv");
    let file = dir.0.join("data.csv");
    fs::write(&file, "name,qty\napple,3\n").unwrap();
    let mut ed = test_ed("name,qty\napple,3\n");
    ed.bs_mut().buf.name = Some(file.clone());
    ed.text_w = 100;
    ed.text_h = 20;
    ed.toggle_rendered_view();
    assert!(ed.diff_view.is_some(), "the CSV opened as a table");
    fs::write(&file, "name,qty\npear,12\n").unwrap();
    ed.reload_view();
    let v = ed.diff_view.as_ref().expect("the view survived the reread");
    let shown: String = (0..40)
        .map(|i| v.line_text(i))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(shown.contains("pear"), "the reread file is drawn: {shown}");
    assert!(
        !shown.contains("apple"),
        "and the stale row is gone: {shown}"
    );
}

#[test]
fn m_p_shows_merge_conflicts_ours_against_theirs() {
    let mut ed = test_ed(
        "fn main() {\n<<<<<<< HEAD\n    let total = 1;\n=======\n    let sum = 1;\n>>>>>>> feature\n}",
    );
    ed.bs_mut().buf.name = Some(PathBuf::from("/tmp/rano_conflict.rs"));
    ed.text_w = 100;
    ed.text_h = 20;
    ed.diff_split = true;
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    let rows = diff_view_text(&ed);
    assert!(rows[0].starts_with("1 conflict"), "{rows:?}");
    let pair = rows
        .iter()
        .find(|r| r.contains("let total"))
        .expect("{rows:?}");
    let (left, right) = pair.split_once('│').expect("two panels");
    assert!(
        left.contains("let total") && right.contains("let sum"),
        "{pair:?}"
    );
    assert!(
        ed.diff_view
            .as_ref()
            .unwrap()
            .header()
            .contains("Conflict 1/1")
    );
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert!(ed.diff_view.is_none());
}

const CONFLICTED: &str = "fn main() {\n<<<<<<< HEAD\n    let total = 1;\n=======\n    let sum = 1;\n>>>>>>> feature\n    mid();\n<<<<<<< HEAD\n    one();\n||||||| base\n    zero();\n=======\n    two();\n>>>>>>> feature\n}";

fn conflict_ed() -> Editor {
    let mut ed = test_ed(CONFLICTED);
    ed.bs_mut().buf.name = Some(PathBuf::from("/tmp/rano_resolve.rs"));
    ed.text_w = 120;
    ed.text_h = 30;
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    assert!(ed.diff_view.is_some());
    ed
}

#[test]
fn the_conflict_view_moves_between_conflicts_and_compares_with_the_base() {
    let mut ed = conflict_ed();
    ed.text_h = 6;
    assert!(
        ed.diff_view
            .as_ref()
            .unwrap()
            .header()
            .contains("Conflict 1/2")
    );
    press(&mut ed, KeyCode::Char('n'), Mods::NONE);
    let v = ed.diff_view.as_ref().unwrap();
    assert!(v.header().contains("Conflict 2/2"), "{}", v.header());
    let first: String = v.lines[v.top]
        .spans
        .iter()
        .map(|s| s.content.as_str())
        .collect();
    assert!(first.starts_with("▶ Conflict 2 of 2"), "{first:?}");
    press(&mut ed, KeyCode::Char('n'), Mods::NONE);
    assert!(
        ed.diff_view
            .as_ref()
            .unwrap()
            .header()
            .contains("Conflict 2/2")
    );
    press(&mut ed, KeyCode::Char('c'), Mods::NONE);
    let rows = diff_view_text(&ed);
    assert!(
        ed.diff_view
            .as_ref()
            .unwrap()
            .header()
            .contains("base/ours")
    );
    assert!(rows.iter().any(|r| r.contains("zero()")), "{rows:?}");
    press(&mut ed, KeyCode::Char('p'), Mods::NONE);
    assert!(
        ed.diff_view
            .as_ref()
            .unwrap()
            .header()
            .contains("Conflict 1/2")
    );
}

#[test]
fn taking_a_side_resolves_one_conflict_as_one_undo_step() {
    let mut ed = conflict_ed();
    press(&mut ed, KeyCode::Char('t'), Mods::NONE);
    assert_eq!(
        lines(&ed)[..3],
        ["fn main() {", "    let sum = 1;", "    mid();"],
        "{:?}",
        lines(&ed)
    );
    let v = ed.diff_view.as_ref().expect("still open");
    assert!(v.header().contains("Conflict 1/1"), "{}", v.header());
    assert!(ed.status_text().unwrap().contains("1 conflict left"));
    press(&mut ed, KeyCode::Char('b'), Mods::NONE);
    assert!(ed.diff_view.is_none());
    assert!(ed.status_text().unwrap().contains("All conflicts resolved"));
    assert_eq!(
        lines(&ed),
        vec![
            "fn main() {",
            "    let sum = 1;",
            "    mid();",
            "    one();",
            "    two();",
            "}"
        ]
    );
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert!(lines(&ed).contains(&"<<<<<<< HEAD".to_string()));
    assert!(lines(&ed).contains(&"    let sum = 1;".to_string()));
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed).join("\n"), CONFLICTED);
}

fn screen(ed: &Editor, w: u16, h: u16) -> Vec<String> {
    let s = ui::Screen::of(ed, w, h);
    (0..h).map(|y| s.row(y)).collect()
}

#[test]
fn a_prefix_waits_for_its_next_key_and_esc_abandons_it() {
    let mut ed = test_ed("- [ ] task");
    press(&mut ed, KeyCode::Char('t'), Mods::ALT);
    assert_eq!(ed.pending.keys.len(), 1, "M-t is a prefix");
    assert!(ed.pending_card().is_none(), "its card waits a moment");
    assert!(ed.card_due().is_some());
    ed.pending.since = Some(Instant::now() - Duration::from_secs(1));
    let (m, _) = ed.pending_card().expect("card");
    assert_eq!(m.name, "todo");
    let rows = screen(&ed, 80, 16);
    assert!(rows.iter().any(|r| r.contains("todo M-t-")), "{rows:#?}");
    assert!(
        rows.iter()
            .any(|r| r.contains("Tick") && r.contains("Decline")),
        "{rows:#?}"
    );
    assert!(ed.bar_items().iter().any(|(k, t)| k == "t" && t == "Tick"));
    press(&mut ed, KeyCode::Char('t'), Mods::NONE);
    assert!(ed.pending.keys.is_empty());
    assert_eq!(lines(&ed)[0], "- [x] task", "M-t t ticked it");
    press(&mut ed, KeyCode::Char('t'), Mods::ALT);
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert_eq!(ed.status_text().as_deref(), Some("Quit"));
    press(&mut ed, KeyCode::Char('t'), Mods::ALT);
    press(&mut ed, KeyCode::Char('q'), Mods::NONE);
    assert_eq!(ed.status_text().as_deref(), Some("M-t q is undefined"));
    assert_eq!(lines(&ed)[0], "- [x] task", "nothing was typed");
}

#[test]
fn the_help_key_shows_its_card_at_once_and_opens_pages() {
    let mut ed = test_ed("text");
    ed.text_w = 100;
    ed.text_h = 30;
    press(&mut ed, KeyCode::Char('g'), Mods::CTRL);
    assert!(ed.pending_card().is_some(), "help shows at once");
    press(&mut ed, KeyCode::Char('b'), Mods::NONE);
    let v = ed.info.as_ref().expect("the bindings page");
    let text: Vec<String> = v
        .lines
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_str()).collect())
        .collect();
    assert!(
        text.iter()
            .any(|r| r.contains("C-o") && r.contains("Write Out")),
        "{text:#?}"
    );
    assert!(
        text.iter()
            .any(|r| r.contains("M-t t") && r.contains("Tick")),
        "{text:#?}"
    );
    assert!(
        text.iter()
            .any(|r| r.contains("Conflict view") || r.contains("Patch and conflict"))
    );
    press(&mut ed, KeyCode::Char('z'), Mods::NONE);
    assert_eq!(lines(&ed), vec!["text"]);
    press(&mut ed, KeyCode::Char('q'), Mods::NONE);
    assert!(ed.info.is_none());
    press(&mut ed, KeyCode::Char('g'), Mods::CTRL);
    press(&mut ed, KeyCode::Char('g'), Mods::CTRL);
    assert_eq!(ed.info.as_ref().unwrap().title, "Help");
}

#[test]
fn describe_key_says_what_a_key_runs_even_through_a_prefix() {
    let mut ed = test_ed("text");
    let page = |ed: &Editor| -> String {
        ed.info
            .as_ref()
            .unwrap()
            .lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_str())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    press(&mut ed, KeyCode::Char('g'), Mods::CTRL);
    press(&mut ed, KeyCode::Char('k'), Mods::NONE);
    press(&mut ed, KeyCode::Char('k'), Mods::CTRL);
    let p = page(&ed);
    assert!(p.contains("C-k runs Cut") && p.contains("(cut)"), "{p}");
    assert_eq!(lines(&ed), vec!["text"], "described, not run");
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    press(&mut ed, KeyCode::Char('g'), Mods::CTRL);
    press(&mut ed, KeyCode::Char('k'), Mods::NONE);
    press(&mut ed, KeyCode::Char('t'), Mods::ALT);
    press(&mut ed, KeyCode::Char('x'), Mods::NONE);
    assert!(page(&ed).contains("M-t x runs Decline"), "{}", page(&ed));
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    press(&mut ed, KeyCode::Char('g'), Mods::CTRL);
    press(&mut ed, KeyCode::Char('k'), Mods::NONE);
    press(&mut ed, KeyCode::Char('y'), Mods::ALT);
    assert!(page(&ed).contains("M-y is not bound"), "{}", page(&ed));
}

#[test]
fn m_x_runs_a_command_by_name_and_offers_recent_ones_first() {
    let mut ed = test_ed("text");
    press(&mut ed, KeyCode::Char('x'), Mods::ALT);
    assert!(ed.palette.is_some());
    press_text(&mut ed, "wri out");
    assert_eq!(lines(&ed), vec!["text"], "the query is not the text");
    assert_eq!(ed.palette.as_ref().unwrap().items[0], "write-out");
    let rows = screen(&ed, 100, 20);
    assert!(
        rows.iter().any(|r| r.starts_with("M-x wri out")),
        "{rows:#?}"
    );
    assert!(
        rows.iter()
            .any(|r| r.contains("Write Out") && r.contains("C-o")),
        "{rows:#?}"
    );
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert!(ed.palette.is_none());
    assert_eq!(
        ed.prompt.as_ref().map(|p| p.kind),
        Some(PromptKind::WriteName)
    );
    ed.prompt = None;
    press(&mut ed, KeyCode::Char('x'), Mods::ALT);
    assert_eq!(ed.palette.as_ref().unwrap().items[0], "write-out");
    assert!(ed.palette.as_ref().unwrap().items.len() > 40);
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert!(ed.palette.is_none());
    press(&mut ed, KeyCode::Char('x'), Mods::ALT);
    press_text(&mut ed, "qqqq");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert!(ed.status_text().unwrap().contains("No command matches"));
}

#[test]
fn a_view_puts_its_own_keys_on_the_bar() {
    let mut ed = conflict_ed();
    let bar = ed.bar_items();
    assert!(
        bar.iter().any(|(k, t)| k == "o" && t == "Take Ours"),
        "{bar:?}"
    );
    assert!(
        bar.iter().any(|(k, t)| k == "s" && t == "Split/Unified"),
        "{bar:?}"
    );
    press(&mut ed, KeyCode::Char('z'), Mods::NONE);
    assert_eq!(lines(&ed).join("\n"), CONFLICTED);
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert!(
        ed.bar_items()
            .iter()
            .any(|(k, t)| k == "C-x" && t == "Exit")
    );
}

const SUN_PNG_W: u32 = 200;
const SUN_PNG_H: u32 = 100;

/// A PNG-shaped file: signature, then a real IHDR. Nothing decodes it — the
/// terminal does.
fn write_png(path: &std::path::Path, w: u32, h: u32) {
    let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
    v.extend_from_slice(&13u32.to_be_bytes());
    v.extend_from_slice(b"IHDR");
    v.extend_from_slice(&w.to_be_bytes());
    v.extend_from_slice(&h.to_be_bytes());
    v.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
    fs::write(path, v).unwrap();
}

fn picture_rows(ed: &Editor) -> Vec<String> {
    ed.diff_view
        .as_ref()
        .expect("a view")
        .lines
        .iter()
        .map(|l| l.plain())
        .collect()
}

fn graphics(ed: &mut Editor) -> Vec<String> {
    ed.take_graphics()
        .iter()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .collect()
}

/// M-P on a PNG draws it: placeholder rows plus the upload, before the frame.
#[test]
fn m_p_on_a_png_hands_the_terminal_a_picture_to_fill_the_cells_with() {
    let d = temp_dir("png");
    let file = d.0.join("sun.png");
    write_png(&file, SUN_PNG_W, SUN_PNG_H);
    let mut ed = test_ed("the buffer is the file's bytes, and they are not the picture");
    ed.bs_mut().buf.name = Some(file.clone());
    ed.text_w = 120;
    ed.text_h = 20;
    ed.images = true;
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    let rows = picture_rows(&ed);
    let cells = crate::term::graphics::image_cells(
        Some(SUN_PNG_W),
        Some(SUN_PNG_H),
        crate::term::graphics::image_box(120),
    );
    assert_eq!(rows.len(), cells.1 as usize, "one row per row of the box");
    assert!(rows[0].starts_with('\u{10EEEE}'), "{:?}", rows[0]);
    assert_eq!(crate::width::text::width(&rows[0]), cells.0 as usize);
    let header = ed.diff_view.as_ref().unwrap().header();
    assert!(header.contains("Picture"), "{header}");
    assert!(header.contains("sun.png"), "{header}");
    assert_eq!(
        lines(&ed)[0],
        "the buffer is the file's bytes, and they are not the picture"
    );
    let out = graphics(&mut ed);
    assert_eq!(out.len(), 2, "{out:?}");
    assert!(out[0].starts_with("\x1b_Ga=t,f=100,i="), "{:?}", out[0]);
    assert!(out[1].contains("a=p,U=1"), "{:?}", out[1]);
    assert!(out[1].contains(&format!("c={},", cells.0)), "{:?}", out[1]);
    assert!(graphics(&mut ed).is_empty());
    ed.text_w = 200;
    assert!(ed.refresh_diff_view());
    let out = graphics(&mut ed);
    assert_eq!(out.len(), 2, "the picture again, at the new box: {out:?}");
    assert!(graphics(&mut ed).is_empty(), "and then quiet again");
    ed.text_w = 15;
    assert!(ed.refresh_diff_view());
    let rows = picture_rows(&ed);
    assert_eq!(crate::width::text::width(&rows[0]), 15, "{:?}", rows[0]);
    assert!(rows.len() <= crate::term::graphics::IMAGE_MAX_ROWS as usize);
    let out = graphics(&mut ed);
    assert!(out[1].contains("c=15,"), "placed 15 wide: {:?}", out[1]);
    // M-P on a picture is the way out of it, as Esc is.
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    assert!(ed.diff_view.is_some(), "the only buffer is the picture");
    assert!(ed.status_text().unwrap().contains("Last buffer"));
    let other = d.0.join("notes.txt");
    fs::write(&other, "text\n").unwrap();
    ed.config.multibuffer = true;
    assert!(ed.open_at(&other, 1, None).is_ok());
    ed.set_current(0);
    assert!(graphics(&mut ed).len() >= 3, "back to the picture");
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    assert!(ed.diff_view.is_none(), "the picture's buffer went with it");
    let out = graphics(&mut ed);
    assert_eq!(out.len(), 1, "and the bytes go with it: {out:?}");
    assert!(out[0].contains("a=d,d=I"), "{:?}", out[0]);
}

/// A markdown preview draws the pictures the document names, under the row that
/// names them.
#[test]
fn a_markdown_preview_in_a_wide_pane_keeps_a_readable_column_centred() {
    let long = "word ".repeat(60);
    let mut ed = test_ed(&format!("# Title\n\n{long}"));
    ed.bs_mut().buf.name = Some(PathBuf::from("/tmp/rano_wide.md"));
    ed.text_w = 240;
    ed.text_h = 20;
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    let rows = diff_view_text(&ed);
    assert_eq!(rows[0], format!("{}# Title", " ".repeat(70)), "{rows:?}");
    let prose: Vec<&String> = rows.iter().filter(|r| r.contains("word")).collect();
    assert!(
        prose.len() >= 3,
        "wrapped to the column, not the pane: {rows:?}"
    );
    for r in prose {
        assert!(r.starts_with(&" ".repeat(70)), "{r:?}");
        assert!(r.trim_end().chars().count() <= 170, "{r:?}");
    }
}

#[test]
fn a_wide_code_block_gives_up_margin_to_stay_on_screen() {
    let code = format!("{}\n{}", "x".repeat(20), "y".repeat(200));
    let mut ed = test_ed(&format!("Prose.\n\n```\n{code}\n```\n\n```\nshort\n```\n"));
    ed.bs_mut().buf.name = Some(PathBuf::from("/tmp/rano_code.md"));
    ed.text_w = 240;
    ed.text_h = 30;
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    let rows = diff_view_text(&ed);
    let margin = |needle: &str| {
        let r = rows.iter().find(|r| r.contains(needle)).unwrap();
        r.len() - r.trim_start().len()
    };
    assert_eq!(margin("Prose."), 70, "{rows:?}");
    // A block wider than the column is clipped on the right, not moved left.
    assert_eq!(
        margin("yyyy"),
        70,
        "an over-wide block stays at the text's start: {rows:?}"
    );
    assert_eq!(margin("xxxx"), margin("yyyy"), "one block: {rows:?}");
    assert_eq!(
        margin("short"),
        70,
        "a narrow block keeps the column: {rows:?}"
    );
}

#[test]
fn a_markdown_preview_draws_the_pictures_the_document_names() {
    let d = temp_dir("md_img");
    write_png(&d.0.join("sun.png"), SUN_PNG_W, SUN_PNG_H);
    let text = "Intro, and sun.png named early.\n\n![the sun](sun.png)\n\nAfter.\n";
    let mut ed = test_ed(text);
    ed.bs_mut().buf.name = Some(d.0.join("notes.md"));
    ed.text_w = 120;
    ed.text_h = 24;
    ed.images = true;
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    let rows = picture_rows(&ed);
    let reference = rows
        .iter()
        .position(|r| r.contains("the sun"))
        .unwrap_or_else(|| panic!("{rows:?}"));
    assert!(
        rows[reference + 1].starts_with(&format!("{}\u{10EEEE}", " ".repeat(10))),
        "centred with the prose: {rows:?}"
    );
    assert!(rows[0].contains("Intro"), "{rows:?}");
    let out = graphics(&mut ed);
    assert_eq!(out.len(), 2, "{out:?}");
    assert!(out[0].starts_with("\x1b_Ga=t,f=100,i="), "{:?}", out[0]);
    assert!(out[1].contains("a=p,U=1"), "{:?}", out[1]);
    let wide = crate::width::text::width(&rows[reference + 1]);
    // A narrower frame re-splices the picture narrower: the rows are the box.
    ed.text_w = 40;
    assert!(ed.refresh_diff_view());
    let rows = picture_rows(&ed);
    let narrow = crate::width::text::width(&rows[reference + 1]);
    assert!(
        narrow < wide,
        "{narrow} < {wide}: the box followed the frame"
    );
    assert!(rows.iter().any(|r| r.contains("After")), "{rows:?}");
    let out = graphics(&mut ed);
    assert_eq!(out[1].matches("a=p,U=1").count(), 1, "{:?}", out[1]);
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    assert_eq!(graphics(&mut ed).len(), 1, "and dropped with the view");
}

/// A reference that is not there is not an error: the alt text is drawn.
#[test]
fn a_reference_to_a_missing_file_draws_nothing() {
    let d = temp_dir("md_missing");
    let mut ed = test_ed("Before.\n\n![gone](nowhere.png)\n");
    ed.bs_mut().buf.name = Some(d.0.join("notes.md"));
    ed.text_w = 100;
    ed.text_h = 20;
    ed.images = true;
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    assert!(ed.diff_view.is_some(), "the preview still opens");
    let rows = picture_rows(&ed);
    assert!(rows.iter().any(|r| r.contains("gone")), "{rows:?}");
    assert!(!rows.iter().any(|r| r.starts_with('\u{10EEEE}')));
    assert!(graphics(&mut ed).is_empty(), "and nothing is queued for it");
    assert!(ed.status_text().is_none(), "and nothing is said about it");
}

#[test]
fn a_picture_in_tmux_with_passthrough_off_says_the_tmux_answer() {
    let d = temp_dir("png_tmux");
    let file = d.0.join("sun.png");
    write_png(&file, 20, 10);
    let mut ed = test_ed("x");
    ed.bs_mut().buf.name = Some(file);
    ed.images = false;
    ed.tmux_passthrough_off = true;
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    let msg = ed.status_text().expect("a reason is said");
    assert!(
        msg.contains("tmux: set -g allow-passthrough on"),
        "the tmux answer, not the generic refusal: {msg}"
    );
}

#[test]
fn a_picture_says_why_when_the_terminal_takes_none_or_the_file_is_not_a_picture() {
    let d = temp_dir("png_why");
    let file = d.0.join("sun.png");
    write_png(&file, 20, 10);
    let mut ed = test_ed("x");
    ed.bs_mut().buf.name = Some(file.clone());
    ed.images = false;
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    assert!(ed.diff_view.is_none());
    let msg = ed.status_text().unwrap();
    assert!(msg.contains("does not take inline pictures"), "{msg}");
    assert!(graphics(&mut ed).is_empty());
    // A file that is not a picture is refused by name; which refusal depends on
    // the machine.
    for nonsense in ["liar.png", "sun.jpg"] {
        let path = d.0.join(nonsense);
        fs::write(&path, b"not a picture at all, whatever the name says").unwrap();
        let mut ed = test_ed("x");
        ed.bs_mut().buf.name = Some(path);
        ed.images = true;
        press(&mut ed, KeyCode::Char('p'), Mods::ALT);
        assert!(ed.diff_view.is_none());
        let msg = ed.status_text().unwrap();
        assert!(msg.contains(nonsense), "{msg}");
        // **The reason depends on the machine**: no converter, a converter that refuses, a PNG
        // that is not one, or - on a loaded gate - a converter that ran out of its two seconds.
        // What the test is for is that the reader is told, by name, and that nothing is drawn.
        assert!(
            msg.contains("not a PNG")
                || msg.contains("could not read it")
                || msg.contains("no converter found")
                || msg.contains("took more than"),
            "{msg}"
        );
        assert!(graphics(&mut ed).is_empty());
    }
}

/// `c` (mark-clear) drops every mark in EVERY open buffer, not only the one on screen: the
/// docs say "every open file" and the palette's paragraph is the authority. This pins the
/// code to that statement — the one gap a docs-vs-manual rebuild cannot close.
#[test]
fn clearing_marks_reaches_every_open_buffer() {
    let d = temp_dir("clear_marks_scope");
    let one = d.0.join("one.txt");
    let two = d.0.join("two.txt");
    fs::write(&one, "alpha\nbeta\n").unwrap();
    fs::write(&two, "gamma\ndelta\n").unwrap();
    let mut ed = test_ed("");
    ed.config.multibuffer = true;
    assert!(ed.open_at(&one, 1, None).is_ok());
    assert!(ed.open_at(&two, 1, None).is_ok());
    for bs in &mut ed.buffers {
        bs.marks.push(crate::marks::Mark::cite(
            "reply-1",
            1,
            1,
            vec!["x".to_string()],
        ));
    }
    ed.run_command("mark-clear");
    for (i, bs) in ed.buffers.iter().enumerate() {
        assert!(bs.marks.is_empty(), "buffer {i} kept a mark");
    }
}

/// A picture file opens as the picture, not as the text of its bytes. The buffer
/// underneath is the file as it is, so Esc lands in that text.
#[test]
fn opening_a_picture_shows_the_picture() {
    let d = temp_dir("open_png");
    let file = d.0.join("sun.png");
    write_png(&file, SUN_PNG_W, SUN_PNG_H);
    let mut ed = test_ed("");
    ed.text_w = 120;
    ed.text_h = 20;
    ed.images = true;
    assert!(ed.open_at(&file, 1, None).is_ok());
    let rows = picture_rows(&ed);
    assert!(rows[0].starts_with('\u{10EEEE}'), "{:?}", rows[0]);
    assert!(ed.diff_view.as_ref().unwrap().header().contains("Picture"));
    assert_eq!(graphics(&mut ed).len(), 2);
    // Escaping the picture leaves the file, not the view; with nothing behind it
    // the picture stays.
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert!(ed.diff_view.is_some(), "the picture is the only thing here");
    assert!(ed.status_text().unwrap().contains("Last buffer"));
    assert!(!ed.bs().buf.modified, "and the file was never touched");
    press(&mut ed, KeyCode::F(8), Mods::NONE);
    assert_eq!(
        ed.prompt.as_ref().map(|p| p.kind),
        Some(PromptKind::OpenName)
    );
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert!(ed.prompt.is_none());
    assert!(ed.diff_view.is_some(), "and the picture is still up");
    ed.config.multibuffer = true;
    let other = d.0.join("notes.txt");
    fs::write(&other, "plain text\n").unwrap();
    assert!(ed.open_at(&other, 1, None).is_ok());
    assert!(ed.diff_view.is_none(), "a text file opens as text");
    ed.set_current(0);
    assert!(
        ed.diff_view.is_some(),
        "back to the picture, as the picture"
    );
    let out = graphics(&mut ed);
    assert!(out.iter().any(|c| c.contains("a=d,d=I")), "{out:?}");
    assert!(out.iter().any(|c| c.contains("a=t,f=100")), "{out:?}");
    assert!(out.last().unwrap().contains("a=p,U=1"), "{out:?}");
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert!(ed.diff_view.is_none(), "the picture's buffer went with it");
    assert_eq!(ed.buffers.len(), 1);
    assert_eq!(
        ed.bs().buf.name.as_deref(),
        Some(other.as_path()),
        "and the file beside it is current"
    );
    // A terminal that takes no pictures says nothing on the way in; the file is
    // read as text.
    let mut ed = test_ed("");
    ed.images = false;
    assert!(ed.open_at(&file, 1, None).is_ok());
    assert!(ed.diff_view.is_none());
    let msg = ed.status_text().unwrap_or_default();
    assert!(!msg.contains("pictures"), "{msg}");
    assert!(msg.starts_with("Read"), "the ordinary reading: {msg}");
}

/// A copy must reach the system clipboard, not only rano's own cutbuffer.
#[test]
fn a_copy_reaches_the_terminal_clipboard() {
    let mut ed = test_ed("one\ntwo\nthree\n");
    // M-6 over a marked region: exactly the characters.
    ed.bs_mut().mark = Some(Pos { row: 0, col: 1 });
    ed.bs_mut().cursor = Pos { row: 1, col: 1 };
    press(&mut ed, KeyCode::Char('6'), Mods::ALT);
    assert_eq!(ed.take_clipboard().as_deref(), Some("ne\nt"));
    assert!(ed.take_clipboard().is_none(), "and it is taken once");
    assert_eq!(ed.cut.len(), 2);
    // A selection that starts at a row's first column is line-wise: the newline
    // comes back.
    ed.bs_mut().mark = Some(Pos { row: 0, col: 0 });
    ed.bs_mut().cursor = Pos { row: 1, col: 2 };
    press(&mut ed, KeyCode::Char('6'), Mods::ALT);
    assert_eq!(ed.take_clipboard().as_deref(), Some("one\ntw\n"));
    // ^K cuts what is selected, and the clipboard takes it too.
    press(&mut ed, KeyCode::Char('k'), Mods::CTRL);
    assert_eq!(ed.take_clipboard().as_deref(), Some("one\ntw\n"));
    assert_eq!(lines(&ed), vec!["o", "three"]);
    let mut ed = test_ed("first\nsecond\n");
    press(&mut ed, KeyCode::Char('k'), Mods::CTRL);
    assert_eq!(ed.take_clipboard().as_deref(), Some("first\n"));
    assert_eq!(lines(&ed)[0], "second");
    let mut ed = test_ed("alpha beta\nsecond line\n");
    ed.text_w = 40;
    ed.text_h = 10;
    // No gutter, so a pane column is a character column: 0 to 5 is `alpha`.
    ed.show_line_numbers = false;
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 1, 0)));
    assert!(ed.handle_mouse(me(MouseKind::Drag(MouseButton::Left), 1, 5)));
    ed.handle_mouse(me(MouseKind::Release(MouseButton::Left), 1, 5));
    assert_eq!(ed.take_clipboard().as_deref(), Some("alpha"));
    ed.bs_mut().mark = None;
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 1, 2)));
    ed.handle_mouse(me(MouseKind::Release(MouseButton::Left), 1, 2));
    assert!(ed.take_clipboard().is_none(), "a click is not a copy");
}

/// A save into a directory that is not there is offered, not failed.
#[test]
fn saving_into_a_missing_directory_offers_to_create_it() {
    let d = temp_dir("mkdir");
    let deep = d.0.join("one/two/three");
    let file = deep.join("notes.txt");
    let mut ed = test_ed("hello\n");
    ed.bs_mut().buf.modified = true;
    ed.do_write(file.display().to_string());
    assert_eq!(
        ed.prompt.as_ref().map(|p| p.kind),
        Some(PromptKind::ConfirmMkdir),
        "the question is asked"
    );
    assert!(!deep.exists(), "and nothing is created before the answer");
    // n keeps everything as it was: no directory, no file, still modified.
    press(&mut ed, KeyCode::Char('n'), Mods::NONE);
    assert!(ed.prompt.is_none());
    assert!(!deep.exists());
    assert!(ed.bs().buf.modified, "the buffer is still unsaved");
    assert!(
        ed.status_text().unwrap().contains("Not saved"),
        "and says so"
    );
    // y makes every directory on the way and retries the write.
    let mut ed = test_ed("hello\n");
    ed.bs_mut().buf.modified = true;
    ed.do_write(file.display().to_string());
    press(&mut ed, KeyCode::Char('y'), Mods::NONE);
    assert!(ed.prompt.is_none());
    assert_eq!(fs::read_to_string(&file).unwrap(), "hello\n");
    assert!(!ed.bs().buf.modified, "saved");
    assert_eq!(ed.bs().buf.name.as_deref(), Some(file.as_path()));
    // Esc answers no like n, and the quit a save was waiting for goes with it.
    let mut ed = test_ed("x\n");
    ed.bs_mut().buf.modified = true;
    ed.quit_after_save = true;
    // A directory that is still missing: the `y` above created the first one.
    ed.do_write(d.0.join("four/five/other.txt").display().to_string());
    assert_eq!(
        ed.prompt.as_ref().map(|p| p.kind),
        Some(PromptKind::ConfirmMkdir)
    );
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert!(ed.prompt.is_none());
    assert!(!ed.quit_after_save, "the quit is off");
    assert!(
        !ed.wants_quit(),
        "and a save that could not write does not exit"
    );
}

/// gofmt on save: the buffer is formatted before the write, as one undo step.
#[test]
fn saving_a_go_file_runs_gofmt_first() {
    if crate::lsp::find_bin("gofmt") == "gofmt" {
        eprintln!("skip: gofmt not found");
        return;
    }
    let d = temp_dir("gofmt");
    let file = d.0.join("main.go");
    let spaces = "package main\n\nfunc main() {\n    println(1)\n}\n";
    fs::write(&file, spaces).unwrap();
    let mut ed = test_ed(spaces);
    ed.bs_mut().buf.name = Some(file.clone());
    ed.text_w = 60;
    ed.text_h = 20;
    press(&mut ed, KeyCode::Char('o'), Mods::CTRL);
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    let written = fs::read_to_string(&file).unwrap();
    assert!(
        written.contains("\tprintln(1)"),
        "gofmt wrote tabs: {written:?}"
    );
    assert!(!written.contains("    println"), "{written:?}");
    assert_eq!(lines(&ed).join("\n") + "\n", written);
    assert!(!ed.bs().buf.modified, "and the save landed");
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert!(
        lines(&ed).join("\n").contains("    println(1)"),
        "M-U undoes it"
    );
    let mut ed = test_ed(&written);
    ed.bs_mut().buf.name = Some(file.clone());
    press(&mut ed, KeyCode::Char('o'), Mods::CTRL);
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(lines(&ed).join("\n") + "\n", written);
    let rs = d.0.join("main.rs");
    let rust = "fn main() {\n    let x = 1;\n}\n";
    fs::write(&rs, rust).unwrap();
    let mut ed = test_ed(rust);
    ed.bs_mut().buf.name = Some(rs.clone());
    press(&mut ed, KeyCode::Char('o'), Mods::CTRL);
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(fs::read_to_string(&rs).unwrap(), rust);
}

/// A folder opens as a listing (the dired), read-only; `RET` enters the cursor's
/// entry.
#[test]
fn a_folder_opens_as_a_listing_and_ret_enters_it() {
    let d = temp_dir("dired");
    let src = d.0.join("src");
    std::fs::create_dir_all(src.join("deep")).unwrap();
    fs::write(d.0.join("README.md"), "hello\n").unwrap();
    fs::write(src.join("main.rs"), "fn main() {}\n").unwrap();
    let mut ed = test_ed("");
    ed.text_h = 20;
    assert!(ed.open_at(&d.0, 1, None).is_ok(), "a folder is an open");
    assert_eq!(ed.bs().buf.name.as_deref(), Some(d.0.as_path()));
    assert_eq!(ed.bs().dir.as_deref(), Some(d.0.as_path()));
    assert!(ed.bs().read_only, "a listing is a view, not a document");
    assert_eq!(lines(&ed), vec!["src/", "README.md"]);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 0 });
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(ed.bs().buf.name.as_deref(), Some(src.as_path()));
    assert_eq!(lines(&ed), vec!["deep/", "main.rs"]);
    press(&mut ed, KeyCode::Char('-'), Mods::NONE);
    assert_eq!(ed.bs().buf.name.as_deref(), Some(d.0.as_path()));
    ed.bs_mut().cursor = Pos { row: 1, col: 0 };
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert!(ed.bs().dir.is_none(), "a file is not a listing");
    assert_eq!(lines(&ed), vec!["hello"]);
    assert_eq!(
        ed.bs().buf.name.as_deref(),
        Some(d.0.join("README.md").as_path())
    );
}

#[test]
fn a_listing_refreshes_keeps_its_place_and_refuses_edits() {
    let d = temp_dir("dired_r");
    fs::write(d.0.join("b.txt"), "x").unwrap();
    fs::write(d.0.join("d.txt"), "x").unwrap();
    let mut ed = test_ed("");
    ed.text_h = 20;
    assert!(ed.open_at(&d.0, 1, None).is_ok());
    ed.bs_mut().cursor = Pos { row: 1, col: 0 };
    assert_eq!(lines(&ed)[1], "d.txt");
    // A file appears while the listing is open: r sees it, and the cursor stays
    // on its entry.
    fs::write(d.0.join("c.txt"), "x").unwrap();
    press(&mut ed, KeyCode::Char('r'), Mods::NONE);
    assert_eq!(lines(&ed), vec!["b.txt", "c.txt", "d.txt"]);
    assert_eq!(
        lines(&ed)[ed.bs().cursor.row],
        "d.txt",
        "the cursor followed it"
    );
    // It is a view: an edit is refused with a line saying so. (A bare letter
    // types nothing — a mode's map is on top; `^K` is an edit.)
    press(&mut ed, KeyCode::Char('k'), Mods::CTRL);
    assert_eq!(lines(&ed), vec!["b.txt", "c.txt", "d.txt"]);
    assert!(!ed.bs().buf.modified);
    let msg = ed.status_text().unwrap_or_default();
    assert!(msg.contains("Read-only"), "{msg}");
}

#[test]
fn a_folder_that_is_not_there_says_so_and_changes_nothing() {
    let mut ed = test_ed("the buffer stays");
    ed.do_dir("/no/such/folder/at/all".to_string());
    assert!(ed.bs().dir.is_none());
    assert_eq!(lines(&ed), vec!["the buffer stays"]);
    assert!(ed.status_text().unwrap().contains("No such folder"));
    let d = temp_dir("dired_f8");
    fs::write(d.0.join("one.txt"), "x").unwrap();
    assert!(ed.open_file(&d.0.display().to_string()));
    assert_eq!(lines(&ed), vec!["one.txt"]);
}

/// A WAT plugin for the editor tests: `hook` answers a fixed text, without a wasm
/// toolchain.
fn wat_hook(hook: &str, out: &str) -> Vec<u8> {
    wat_hook_arity(hook, out, "i32 i32")
}

/// The same, at the arity the hook is called at: `on_open` takes two, `provider_open` four.
fn wat_hook_arity(hook: &str, out: &str, params: &str) -> Vec<u8> {
    let mut body = String::new();
    for (i, b) in out.bytes().enumerate() {
        body.push_str(&format!(
            "(i32.store8 (i32.const {}) (i32.const {}))",
            1024 + i,
            b
        ));
    }
    let src = format!(
        r#"(module
            (memory (export "memory") 4)
            (func (export "rano_abi") (result i32) i32.const 1)
            (func (export "rano_alloc") (param i32) (result i32) i32.const 1024)
            (func (export "{hook}") (param {params}) (result i32)
              {body}
              (i32.store (i32.const 2048) (i32.const 1024))
              (i32.store (i32.const 2052) (i32.const {n}))
              i32.const 2048))"#,
        n = out.len()
    );
    wat::parse_str(&src).expect("valid wat")
}

/// A `provider_open` that fails: the block it answers with is past its own memory, which
/// the host reads as an errored hook rather than as an answer.
fn wat_provider_fails() -> Vec<u8> {
    wat::parse_str(
        r#"(module
            (memory (export "memory") 4)
            (func (export "rano_abi") (result i32) i32.const 1)
            (func (export "rano_alloc") (param i32) (result i32) i32.const 1024)
            (func (export "provider_open") (param i32 i32 i32 i32) (result i32)
              i32.const 1048576))"#,
    )
    .expect("valid wat")
}

/// The open hook: the hook's answer is the text, and opening is a reading, not an
/// edit.
#[test]
fn opening_a_file_runs_the_open_hook() {
    let d = temp_dir("plugin_open");
    let f = d.0.join("notes.txt");
    fs::write(&f, "original\n").unwrap();
    let mut ed = test_ed("");
    ed.set_plugin_bytes(
        &wat_hook("on_open", "hooked\n"),
        PathBuf::from("plugin.wasm"),
    );
    assert!(ed.open_at(&f, 1, None).is_ok());
    assert_eq!(lines(&ed), vec!["hooked"]);
    assert_eq!(
        fs::read_to_string(&f).unwrap(),
        "original\n",
        "the file is untouched"
    );
    assert!(!ed.bs().buf.modified, "reading is not an edit");
}

/// The save hook: what is written is the hook's answer, as one undo step.
#[test]
fn saving_runs_the_save_hook_and_the_buffer_is_what_was_written() {
    let d = temp_dir("plugin_save");
    let f = d.0.join("out.txt");
    fs::write(&f, "before\n").unwrap();
    let mut ed = test_ed("before\n");
    ed.bs_mut().buf.name = Some(f.clone());
    ed.set_plugin_bytes(
        &wat_hook("on_save", "after\n"),
        PathBuf::from("plugin.wasm"),
    );
    press(&mut ed, KeyCode::Char('o'), Mods::CTRL);
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(fs::read_to_string(&f).unwrap(), "after\n");
    assert_eq!(lines(&ed), vec!["after"]);
    assert!(!ed.bs().buf.modified);
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["before"], "M-U undoes the plugin's step");
}

/// A hook that fails is skipped, never a failed save; the line names the plugin.
#[test]
fn a_trapping_plugin_leaves_the_save_intact() {
    let d = temp_dir("plugin_trap");
    let f = d.0.join("out.txt");
    fs::write(&f, "mine\n").unwrap();
    let mut ed = test_ed("mine\n");
    ed.bs_mut().buf.name = Some(f.clone());
    let trap = wat::parse_str(
        r#"(module
            (memory (export "memory") 1)
            (func (export "rano_abi") (result i32) i32.const 1)
            (func (export "rano_alloc") (param i32) (result i32) i32.const 1024)
            (func (export "on_save") (param i32 i32) (result i32) unreachable))"#,
    )
    .unwrap();
    ed.set_plugin_bytes(&trap, PathBuf::from("trap.wasm"));
    press(&mut ed, KeyCode::Char('o'), Mods::CTRL);
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(
        fs::read_to_string(&f).unwrap(),
        "mine\n",
        "the save went through"
    );
    assert!(!ed.bs().buf.modified);
    let msg = ed.status_text().unwrap_or_default();
    assert!(msg.contains("trap.wasm"), "{msg}");
    assert!(
        msg.contains("Wrote"),
        "the save's own line is still there: {msg}"
    );
}

/// The load probe: what each hook costs, said the moment the plugin is set. The hook's answer
/// to the probe's 64 KiB is not an edit - it reaches no buffer, no cursor and no file.
#[test]
fn the_load_probe_says_what_each_hook_costs_and_touches_nothing() {
    let d = temp_dir("plugin_probe_load");
    let f = d.0.join("notes.txt");
    fs::write(&f, "keep me\n").unwrap();
    let mut ed = test_ed("");
    assert!(ed.open_at(&f, 1, None).is_ok());
    let before = lines(&ed);
    ed.set_plugin_bytes(
        &wat_hook("on_open", "PROBED\n"),
        PathBuf::from("probe_says.wasm"),
    );
    let said = ed.status_text().unwrap_or_default();
    assert!(said.contains("on_open"), "the hook is named: {said}");
    assert!(said.contains("ms/MiB"), "the rate is printed: {said}");
    assert!(said.contains("fuel"), "the fuel is printed: {said}");
    assert_eq!(ed.plugin_probe.len(), 1, "one report per hook");
    let cost = ed.plugin_probe[0].cost.expect("the hook ran");
    assert_eq!(cost.bytes, crate::plugin::PROBE_BYTES, "on 64 KiB");
    assert!(
        cost.fuel > 0,
        "the figure `last_fuel` used to hold: {}",
        cost.fuel
    );
    assert_eq!(
        lines(&ed),
        before,
        "the probe's answer never entered the buffer"
    );
    assert!(!ed.bs().buf.modified, "a probe is not an edit");
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 0, col: 0 },
        "the cursor never moved"
    );
    assert_eq!(
        fs::read_to_string(&f).unwrap(),
        "keep me\n",
        "nothing was written"
    );
}

/// A plugin that loads and then traps the moment a hook is called: what a reload's probe meets
/// when the new source is worse than the one running.
fn wat_trapping(hook: &str) -> Vec<u8> {
    wat::parse_str(format!(
        r#"(module
            (memory (export "memory") 4)
            (func (export "rano_abi") (result i32) i32.const 1)
            (func (export "rano_alloc") (param i32) (result i32) i32.const 1024)
            (func (export "{hook}") (param i32 i32) (result i32) unreachable))"#
    ))
    .expect("valid wat")
}

/// The reload that works: the file on disk is read again and the module it now holds is what
/// answers.
#[test]
fn a_reload_swaps_in_the_module_the_file_now_holds() {
    let d = temp_dir("plugin_reload_swap");
    let at = d.0.join("swap.wasm");
    fs::write(&at, wat_hook("on_open", "OLD\n")).unwrap();
    let mut ed = test_ed("");
    ed.set_plugin_bytes(&wat_hook("on_open", "OLD\n"), at.clone());
    let hook_answer = |ed: &Editor| {
        ed.plugin
            .as_ref()
            .expect("a plugin is loaded")
            .open("x")
            .unwrap()
    };
    assert_eq!(hook_answer(&ed).as_deref(), Some("OLD\n"));
    fs::write(&at, wat_hook("on_open", "NEW\n")).unwrap();
    ed.run_command("plugin-reload");
    let said = ed.status_text().unwrap_or_default();
    assert!(said.contains("reloaded"), "the reload is said: {said}");
    assert!(said.contains("swap.wasm"), "the plugin is named: {said}");
    assert_eq!(
        hook_answer(&ed).as_deref(),
        Some("NEW\n"),
        "the module from the file is the one answering: {said}"
    );
    assert_eq!(ed.plugin_probe.len(), 1, "the new module's probe is listed");
}

/// A reload whose source no longer compiles keeps the module that was working and says so once.
#[test]
fn a_reload_that_does_not_compile_keeps_the_old_module() {
    let d = temp_dir("plugin_reload_broken");
    let at = d.0.join("broken.wasm");
    let f = d.0.join("notes.txt");
    fs::write(&f, "keep me\n").unwrap();
    fs::write(&at, wat_hook("on_open", "OLD\n")).unwrap();
    let mut ed = test_ed("");
    ed.set_plugin_bytes(&wat_hook("on_open", "OLD\n"), at.clone());
    fs::write(&at, b"this is not a wasm module").unwrap();
    ed.run_command("plugin-reload");
    let said = ed.status_text().unwrap_or_default();
    assert!(said.contains("refused"), "{said}");
    assert!(
        said.contains("still loaded"),
        "the old module is named: {said}"
    );
    assert_eq!(
        said.matches("broken.wasm").count(),
        1,
        "the refusal is said once: {said}"
    );
    assert_eq!(
        ed.plugin
            .as_ref()
            .expect("a plugin is loaded")
            .open("x")
            .unwrap()
            .as_deref(),
        Some("OLD\n"),
        "the old module is still the one answering"
    );
    assert!(ed.open_at(&f, 1, None).is_ok());
    assert_eq!(lines(&ed), vec!["OLD"], "the editor still opens with it");
}

/// A reload whose module loads and then traps on the probe is refused the same way: the old
/// module stays, and the line says the probe is what stopped it.
#[test]
fn a_reload_that_fails_the_probe_keeps_the_old_module() {
    let d = temp_dir("plugin_reload_probe");
    let at = d.0.join("trap.wasm");
    fs::write(&at, wat_hook("on_open", "OLD\n")).unwrap();
    let mut ed = test_ed("");
    ed.set_plugin_bytes(&wat_hook("on_open", "OLD\n"), at.clone());
    fs::write(&at, wat_trapping("on_open")).unwrap();
    ed.run_command("plugin-reload");
    let said = ed.status_text().unwrap_or_default();
    assert!(said.contains("refused"), "{said}");
    assert!(
        said.contains("probe failed"),
        "the probe is the reason: {said}"
    );
    assert_eq!(
        said.matches("trap.wasm").count(),
        1,
        "the refusal is said once: {said}"
    );
    assert_eq!(
        ed.plugin
            .as_ref()
            .expect("a plugin is loaded")
            .open("x")
            .unwrap()
            .as_deref(),
        Some("OLD\n"),
        "the module that was working is the one still answering"
    );
}

/// `plugin-reload` is reached the way a command with no chord is: typed into `M-x`.
#[test]
fn plugin_reload_is_reached_through_the_palette() {
    let mut ed = test_ed("");
    ed.open_palette();
    for c in "plugin-reload".chars() {
        ed.palette_type(c);
    }
    let items = ed
        .palette
        .as_ref()
        .expect("the palette is open")
        .items
        .clone();
    assert_eq!(
        items.first().copied(),
        Some("plugin-reload"),
        "the best match is the command: {items:?}"
    );
    ed.palette_run();
    let said = ed.status_text().unwrap_or_default();
    assert!(
        said.contains("No plugin to reload"),
        "the palette ran the command: {said}"
    );
}

/// A hook stood down for slowness costs the transform and never the save: what the reader
/// typed is what lands on disk, and the line still says `Wrote`.
#[test]
fn a_stood_down_hook_still_saves_what_the_reader_typed() {
    let d = temp_dir("plugin_slow_save");
    let f = d.0.join("out.txt");
    fs::write(&f, "typed\n").unwrap();
    let mut ed = test_ed("typed\n");
    ed.bs_mut().buf.name = Some(f.clone());
    ed.set_plugin_bytes(
        &wat_hook("on_save", "hooked\n"),
        PathBuf::from("slow_save.wasm"),
    );
    // Every call this hook makes counts as slow, so the three are the next three saves.
    ed.plugin
        .as_mut()
        .expect("the plugin loaded")
        .set_slow_call(Duration::ZERO);
    let save = |ed: &mut Editor| {
        press(ed, KeyCode::Char('o'), Mods::CTRL);
        press(ed, KeyCode::Enter, Mods::NONE);
    };
    save(&mut ed);
    assert_eq!(
        fs::read_to_string(&f).unwrap(),
        "hooked\n",
        "the hook still ran"
    );
    let said = ed.status_text().unwrap_or_default();
    assert!(said.contains("Wrote"), "the save's own line: {said}");
    assert!(
        said.contains("on_save") && said.contains("over 0 ms"),
        "the first slow call is said: {said}"
    );
    save(&mut ed);
    let said = ed.status_text().unwrap_or_default();
    assert!(said.contains("Wrote"), "{said}");
    assert!(
        !said.contains("stood down"),
        "the second is silence: {said}"
    );
    save(&mut ed);
    let said = ed.status_text().unwrap_or_default();
    assert!(
        said.contains("Wrote"),
        "the stand-down does not fail the save: {said}"
    );
    assert!(
        said.contains("stood down"),
        "and the stand-down is said: {said}"
    );
    assert!(ed.plugin.as_ref().expect("loaded").is_disabled("on_save"));
    // The hook never runs again. The reader's own text is what the save writes.
    ed.bs_mut()
        .buf
        .set_rows(vec!["typed again".chars().collect()]);
    save(&mut ed);
    assert_eq!(
        fs::read_to_string(&f).unwrap(),
        "typed again\n",
        "the save went through without the hook"
    );
    let said = ed.status_text().unwrap_or_default();
    assert!(said.contains("Wrote"), "{said}");
    assert!(
        !said.contains("plugin"),
        "and nothing is complained about: {said}"
    );
    assert_eq!(
        ed.plugin.as_ref().expect("loaded").slow_calls("on_save"),
        3,
        "a stood-down hook is not called again just to be counted"
    );
}

/// A binary never reaches a plugin: it is read-only and its text is not the file.
#[test]
fn a_binary_file_never_reaches_the_plugin() {
    let d = temp_dir("plugin_binary");
    let f = d.0.join("blob.bin");
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend_from_slice(&[0u8; 64]);
    fs::write(&f, &bytes).unwrap();
    let mut ed = test_ed("");
    ed.set_plugin_bytes(
        &wat_hook("on_open", "hooked\n"),
        PathBuf::from("plugin.wasm"),
    );
    assert!(ed.open_at(&f, 1, None).is_ok());
    assert!(ed.bs().read_only, "a binary is a view");
    assert!(
        !lines(&ed).iter().any(|l| l == "hooked"),
        "the hook did not run: {:?}",
        lines(&ed).first()
    );
}

/// A folder opens through the plugin: `provider_open` is asked first, and its
/// answer becomes the listing.
#[test]
fn a_folder_opens_through_the_plugin() {
    let wasm: &[u8] = include_bytes!("../examples/plugin-dired/plugin.wasm");
    let d = temp_dir("plugin_dired");
    std::fs::create_dir_all(d.0.join("sub")).unwrap();
    fs::write(d.0.join("one.txt"), "one\n").unwrap();
    let mut ed = test_ed("");
    ed.text_h = 20;
    ed.set_plugin_bytes_with(
        wasm,
        PathBuf::from("dired.wasm"),
        crate::plugin::Capabilities {
            read_dir: true,
            ..Default::default()
        },
    );
    assert!(ed.open_at(&d.0, 1, None).is_ok());
    assert_eq!(lines(&ed), vec!["sub/", "one.txt"]);
    assert!(ed.bs().dir.is_some(), "a folder keeps the listing keys");
    assert!(ed.bs().read_only);
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(ed.bs().buf.name.as_deref(), Some(d.0.join("sub").as_path()));
    press(&mut ed, KeyCode::Char('-'), Mods::NONE);
    assert_eq!(ed.bs().buf.name.as_deref(), Some(d.0.as_path()));
    ed.bs_mut().cursor = Pos { row: 1, col: 0 };
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert!(ed.bs().dir.is_none());
    assert_eq!(lines(&ed), vec!["one"]);
}

/// The same folder through the TypeScript plugin: the editor cannot tell the two
/// apart.
#[test]
fn a_folder_opens_through_the_typescript_plugin() {
    let wasm: &[u8] = include_bytes!("../examples/plugin-dired-as/plugin.wasm");
    let d = temp_dir("plugin_dired_as");
    fs::write(d.0.join("one.txt"), "one\n").unwrap();
    let mut ed = test_ed("");
    ed.text_h = 20;
    ed.set_plugin_bytes_with(
        wasm,
        PathBuf::from("dired-as.wasm"),
        crate::plugin::Capabilities {
            read_dir: true,
            ..Default::default()
        },
    );
    assert!(ed.open_at(&d.0, 1, None).is_ok());
    assert_eq!(lines(&ed), vec!["one.txt"]);
    assert!(ed.bs().dir.is_some());
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert!(ed.bs().dir.is_none(), "a file opens as a file");
    assert_eq!(lines(&ed), vec!["one"]);
}

/// The dired ships: with a scripts folder nobody configured, an opened folder is the
/// builtin's listing, and it is unpacked where a person can see and replace it.
#[test]
fn the_shipped_dired_lists_a_folder_with_no_config() {
    let d = temp_dir("builtin_dired");
    let scripts = d.0.join("scripts");
    let folder = d.0.join("folder");
    std::fs::create_dir_all(folder.join("sub")).unwrap();
    fs::write(folder.join("one.txt"), "x").unwrap();
    let mut ed = test_ed("");
    ed.text_h = 20;
    ed.load_builtins_from(&scripts);
    assert!(ed.open_dir(&folder), "a folder is an open");
    assert_eq!(lines(&ed), vec!["sub/", "one.txt"]);
    assert!(ed.bs().dir.is_some(), "the listing keys stay on");
    assert!(ed.bs().read_only, "a listing is a view, not a document");
    // Whose listing it is: a provider answered, so the status is the view's rather than
    // `dirview`'s entry count. The two listings are the same rows; only the door differs.
    let status = ed.status_text().unwrap_or_default();
    assert!(
        status.contains("(view)"),
        "the builtin did not answer: {status}"
    );
    assert!(
        crate::builtin::builtin_dir(&scripts)
            .join("dired.wasm")
            .is_file(),
        "the shipped dired was not unpacked"
    );
}

/// One door, so a folder stays the builtin's the whole time it is open: `RET` into a
/// subfolder, `-` to the parent and `r` to refresh are all `open_dir`.
#[test]
fn a_folder_opened_from_a_listing_stays_the_builtin_s() {
    let d = temp_dir("builtin_dired_nav");
    let scripts = d.0.join("scripts");
    let folder = d.0.join("folder");
    std::fs::create_dir_all(folder.join("sub")).unwrap();
    fs::write(folder.join("sub").join("deep.txt"), "x").unwrap();
    fs::write(folder.join("one.txt"), "x").unwrap();
    let mut ed = test_ed("");
    ed.text_h = 20;
    ed.load_builtins_from(&scripts);
    assert!(ed.open_dir(&folder));
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(
        ed.bs().buf.name.as_deref(),
        Some(folder.join("sub").as_path()),
        "RET entered the subfolder"
    );
    let status = ed.status_text().unwrap_or_default();
    assert!(
        status.contains("(view)"),
        "the subfolder went to `dirview`: {status}"
    );
    press(&mut ed, KeyCode::Char('-'), Mods::NONE);
    assert_eq!(ed.bs().buf.name.as_deref(), Some(folder.as_path()));
    let status = ed.status_text().unwrap_or_default();
    assert!(
        status.contains("(view)"),
        "the parent went to `dirview`: {status}"
    );
    press(&mut ed, KeyCode::Char('r'), Mods::NONE);
    assert_eq!(lines(&ed), vec!["sub/", "one.txt"]);
    let status = ed.status_text().unwrap_or_default();
    assert!(
        status.contains("(view)"),
        "the refresh went to `dirview`: {status}"
    );
}

/// The fallback, first shape: a `built-in/dired.wasm` that will not compile - corrupt
/// bytes, or one its owner edited into nonsense - is named once, and the folder still
/// opens as the Rust listing.
#[test]
fn a_broken_dired_builtin_still_opens_the_rust_listing() {
    let d = temp_dir("dired_broken");
    let scripts = d.0.join("scripts");
    let folder = d.0.join("folder");
    let at = crate::builtin::builtin_dir(&scripts);
    fs::create_dir_all(&at).unwrap();
    fs::write(at.join("dired.wasm"), b"not wasm at all").unwrap();
    std::fs::create_dir_all(folder.join("sub")).unwrap();
    let mut ed = test_ed("");
    ed.text_h = 20;
    ed.load_builtins_from(&scripts);
    let note = ed.plugin_note.clone().unwrap_or_default();
    assert!(
        note.contains("dired.wasm"),
        "the broken builtin was not named: {note}"
    );
    assert!(
        ed.open_dir(&folder),
        "a broken builtin is not a failed open"
    );
    assert_eq!(lines(&ed), vec!["sub/"], "the rust listing is what opened");
    assert!(ed.bs().dir.is_some(), "and it is still a dired");
}

/// The fallback, second shape: the hook was asked and failed. That is a note and the Rust
/// listing, never an empty buffer.
#[test]
fn a_failing_folder_provider_leaves_the_rust_listing() {
    let d = temp_dir("dired_hook_err");
    std::fs::create_dir_all(d.0.join("sub")).unwrap();
    let mut ed = test_ed("");
    ed.text_h = 20;
    ed.set_plugin_bytes(&wat_provider_fails(), PathBuf::from("bad_dired.wasm"));
    assert!(ed.open_dir(&d.0), "a failed hook is not a failed open");
    assert_eq!(lines(&ed), vec!["sub/"], "the rust listing is what opened");
    let status = ed.status_text().unwrap_or_default();
    assert!(
        status.contains("opened the usual way"),
        "the failed hook was not said: {status}"
    );
}

/// A dired of the reader's own, dropped in `scripts/`, is asked before the shipped one and
/// is a file the unpacking never writes to: the builtin lives in `built-in/`, beside it.
#[test]
fn a_dired_of_your_own_is_asked_before_the_shipped_one() {
    let d = temp_dir("dired_shadow");
    let scripts = d.0.join("scripts");
    let folder = d.0.join("folder");
    fs::create_dir_all(&scripts).unwrap();
    std::fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("one.txt"), "x").unwrap();
    let mine = scripts.join("dired.wasm");
    let own = wat_hook_arity("provider_open", "mine\n", "i32 i32 i32 i32");
    fs::write(&mine, &own).unwrap();
    let mut ed = test_ed("");
    ed.text_h = 20;
    ed.load_scripts_from(&scripts);
    ed.load_builtins_from(&scripts);
    assert!(ed.open_dir(&folder));
    assert_eq!(lines(&ed), vec!["mine"], "the reader's own answers first");
    assert_eq!(fs::read(&mine).unwrap(), own, "never overwritten");
    assert!(
        crate::builtin::builtin_dir(&scripts)
            .join("dired.wasm")
            .is_file(),
        "the shipped one goes beside it, not over it"
    );
}

/// The manual is `docs/*.md`, or the build is stale: the text is rebuilt from the
/// files on disk, so a doc edited without rebuilding fails here.
#[test]
fn the_manual_is_the_docs() {
    let p = manual_plugin();
    let got = p
        .provider_open("rano:manual", 80, 24)
        .expect("the provider ran")
        .expect("the manual is mine");
    assert_eq!(got, docs_manual());
    assert!(got.starts_with("# Configuration\n"), "{:.40}", got);
}

/// `provider_open` says "not mine" for an ordinary path, so a file still opens as
/// a file.
#[test]
fn the_manual_is_not_mine_for_an_ordinary_path() {
    let p = manual_plugin();
    for path in [
        "/tmp/notes.txt",
        "src/main.rs",
        "docs/keys.md",
        "rano:manuals",
    ] {
        assert_eq!(
            p.provider_open(path, 80, 24).expect("the provider ran"),
            None,
            "{path} was claimed"
        );
    }
}

/// `M-x manual` opens the manual: the builtin unpacked and loaded from the
/// reader's folder.
#[test]
fn the_manual_opens_read_only_with_the_preview_on() {
    let d = temp_dir("manual_open");
    let mut ed = test_ed("");
    ed.text_w = 80;
    ed.text_h = 24;
    ed.open_manual_from(&d.0);
    assert_eq!(
        ed.bs().buf.name.as_deref(),
        Some(std::path::Path::new("rano:manual"))
    );
    assert!(ed.bs().read_only, "a view is read-only");
    assert!(ed.bs().synthetic, "a view wears no line numbers");
    assert_eq!(
        ed.bs().buf.text(),
        docs_manual(),
        "the buffer holds the docs"
    );
    match ed.diff_view.as_ref().map(|v| &v.source) {
        Some(crate::diffview::Source::Markdown { text, .. }) => {
            assert_eq!(text, &docs_manual(), "the preview is the manual")
        }
        _ => panic!("the manual opens rendered, not as raw markdown"),
    }
    // Unpacked, not overwritten: a second use leaves whatever is there.
    let at = d.0.join("built-in").join("manual.wasm");
    assert_eq!(
        fs::read(&at).unwrap(),
        include_bytes!("../examples/plugin-manual/plugin.wasm"),
        "the shipped build is unpacked byte for byte"
    );
    fs::write(&at, b"my own build").unwrap();
    // Editable means editable: a later editor loads the replacement and says so.
    let mut later = test_ed("");
    later.open_manual_from(&d.0);
    assert_eq!(fs::read(&at).unwrap(), b"my own build", "never overwritten");
    let said = later.status_text().unwrap_or_default();
    assert!(said.contains("not loaded"), "{said}");
}

/// The manual's plugin, loaded from the committed build the binary ships.
fn manual_plugin() -> crate::plugin::Plugin {
    crate::plugin::Plugin::from_bytes(
        include_bytes!("../examples/plugin-manual/plugin.wasm"),
        PathBuf::from("manual.wasm"),
    )
    .expect("the committed plugin loads")
}

/// `docs/*.md` as one document, in name order: the plugin's rule, built from the files on disk.
fn docs_manual() -> String {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs");
    let mut docs: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("docs/")
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "md"))
        .collect();
    docs.sort();
    let mut out = String::new();
    for (i, p) in docs.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(fs::read_to_string(p).unwrap().trim_end_matches('\n'));
        out.push('\n');
    }
    out
}

/// A short file in a tall window draws: the viewport's last row is one past the
/// end, and the highlighter must not index it.
#[test]
fn a_short_file_in_a_tall_window_draws() {
    for wrap in [true, false] {
        for rows in 1..=5usize {
            for text_h in [1usize, 3, 40] {
                let text: String = (0..rows).map(|i| format!("line {i}\n")).collect();
                let mut ed = test_ed(&text);
                ed.wrap = wrap;
                ed.text_h = text_h;
                ed.text_w = 40;
                ed.ensure_wrap_prefix();
                ed.ensure_highlight();
                let rect = crate::render::Rect::new(0, 0, 40, text_h as u16 + 4);
                let mut buf = crate::render::Buffer::empty(rect);
                crate::ui::draw_in(&mut buf, rect, &ed);
            }
        }
    }
    // And scrolled past the end, which is the same index from the other direction.
    let mut ed = test_ed("one\ntwo\nthree");
    ed.wrap = false;
    ed.text_h = 10;
    ed.text_w = 40;
    ed.bs_mut().scroll = 9;
    ed.ensure_highlight();
    let rect = crate::render::Rect::new(0, 0, 40, 14);
    let mut buf = crate::render::Buffer::empty(rect);
    crate::ui::draw_in(&mut buf, rect, &ed);
}

/// A view wears no line numbers, starts no language server, and says rows, not
/// lines.
#[test]
fn a_view_wears_no_line_numbers_and_starts_no_server() {
    let d = temp_dir("view_gutter");
    fs::write(d.0.join("one.txt"), "one\n").unwrap();
    let mut ed = test_ed("");
    ed.show_line_numbers = true;
    ed.text_h = 20;
    assert!(ed.open_at(&d.0, 1, None).is_ok());
    assert!(ed.bs().synthetic);
    assert_eq!(ed.gutter_w(), 0, "a listing has no gutter");
    assert!(ed.bs().lsp.is_none(), "a view starts no server");
}

/// A send from a listing carries the entry under the cursor, not a line of the
/// listing.
#[test]
fn sending_from_a_listing_sends_the_entry_under_the_cursor() {
    use std::cell::RefCell;
    use std::rc::Rc;
    let d = temp_dir("view_send");
    fs::create_dir_all(d.0.join("src")).unwrap();
    fs::write(d.0.join("one.txt"), "one\n").unwrap();
    let mut ed = test_ed("");
    ed.text_h = 20;
    assert!(ed.open_at(&d.0, 1, None).is_ok());
    let got: Rc<RefCell<Vec<crate::send::SendEvent>>> = Rc::default();
    let sink = got.clone();
    ed.on_send = Some(Box::new(move |e| {
        sink.borrow_mut().push(e.clone());
        Ok("sent".into())
    }));
    press(&mut ed, KeyCode::Char('s'), Mods::ALT);
    {
        let g = got.borrow();
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].path.as_deref(), Some(d.0.join("src").as_path()));
        assert_eq!(
            g[0].cursor.line, 1,
            "a view has no line of the target in it"
        );
        assert!(!g[0].modified);
    }
    ed.bs_mut().cursor = Pos { row: 1, col: 0 };
    press(&mut ed, KeyCode::Char('s'), Mods::ALT);
    {
        let g = got.borrow();
        assert_eq!(g.len(), 2);
        assert_eq!(
            g[1].path.as_deref(),
            Some(d.0.join("one.txt").as_path()),
            "the entry under the cursor"
        );
    }
}

/// The example plugin end to end through the editor: a committed wasm build, no
/// toolchain.
#[test]
fn the_example_plugin_transforms_through_the_editor() {
    let wasm: &[u8] = include_bytes!("../examples/plugin-upper/plugin.wasm");
    let d = temp_dir("example_plugin");
    let f = d.0.join("notes.txt");
    fs::write(&f, "hello rano\n").unwrap();
    let mut ed = test_ed("");
    ed.set_plugin_bytes(wasm, PathBuf::from("plugin-upper.wasm"));
    assert!(ed.open_at(&f, 1, None).is_ok());
    assert_eq!(lines(&ed), vec!["HELLO RANO"]);
    assert_eq!(fs::read_to_string(&f).unwrap(), "hello rano\n");
    let note = ed.status_text().unwrap_or_default();
    assert!(note.contains("transformed"), "the open says so: {note}");
    // Type lowercase, then save: the hook's answer becomes the buffer too, one
    // undo step.
    press(&mut ed, KeyCode::End, Mods::NONE);
    press_text(&mut ed, "abc");
    press(&mut ed, KeyCode::Char('o'), Mods::CTRL);
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(fs::read_to_string(&f).unwrap(), "HELLO RANOABC\n");
    assert_eq!(lines(&ed), vec!["HELLO RANOABC"]);
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["HELLO RANOabc"]);
}

/// **`M-k f` asks the fact check about the selection**: the preset, where its answer lands
/// and the place, in one event. `M-k k` is the same event with nothing to send yet.
#[test]
fn m_k_f_sends_the_preset_the_answer_mode_and_the_selection() {
    use crate::ask::{Answer, AskEvent};
    use std::cell::RefCell;
    use std::rc::Rc;
    let mut ed = test_ed("The sky is green.\nWater is wet.\n");
    let got: Rc<RefCell<Vec<AskEvent>>> = Rc::default();
    let sink = got.clone();
    ed.on_ask = Some(Box::new(move |e| {
        sink.borrow_mut().push(e.clone());
        Ok("asked".into())
    }));
    ed.bs_mut().mark = Some(Pos { row: 0, col: 0 });
    ed.bs_mut().cursor = Pos { row: 0, col: 17 };
    press(&mut ed, KeyCode::Char('k'), Mods::ALT);
    press(&mut ed, KeyCode::Char('f'), Mods::NONE);
    {
        let g = got.borrow();
        assert_eq!(g.len(), 1, "one ask, one event");
        assert_eq!(g[0].preset, "fact-check");
        assert_eq!(g[0].answer, Answer::Notes);
        assert!(g[0].prompt.contains("factual claim"), "{}", g[0].prompt);
        let s = g[0].send.selection.as_ref().expect("the selection");
        assert_eq!(s.text, "The sky is green.");
        assert_eq!((s.start.line, s.start.column), (1, 1));
        assert_eq!((s.end.line, s.end.column), (1, 18));
        assert_eq!(g[0].send.cursor.line, 1);
        assert_eq!(g[0].send.path, None, "an unnamed buffer has no path");
        assert_eq!(g[0].send.ask, None, "the prompt travels in the event");
    }
    // `M-k k`: no prompt of its own, because the operator types the question.
    press(&mut ed, KeyCode::Char('k'), Mods::ALT);
    press(&mut ed, KeyCode::Char('k'), Mods::NONE);
    {
        let g = got.borrow();
        assert_eq!(g.len(), 2);
        assert_eq!(g[1].preset, "ask");
        assert!(g[1].prompt.is_empty());
        assert_eq!(g[1].answer, Answer::Chat);
        assert!(g[1].send.selection.is_some(), "the place stays attached");
    }
    // `M-k c` is the clear-marks door, which marks (R3) own; the stub is honest about it.
    press(&mut ed, KeyCode::Char('k'), Mods::ALT);
    press(&mut ed, KeyCode::Char('c'), Mods::NONE);
    let msg = ed.status_text().unwrap_or_default();
    assert!(msg.contains("marks"), "{msg}");
}

/// **A host that only takes sends still hears an ask**, with the prompt as the question; and
/// with neither callback the reader is told, rather than getting silence.
#[test]
fn an_ask_falls_back_to_the_send_callback_and_says_when_there_is_none() {
    use std::cell::RefCell;
    use std::rc::Rc;
    let mut ed = test_ed("one line\n");
    let got: Rc<RefCell<Vec<crate::send::SendEvent>>> = Rc::default();
    let sink = got.clone();
    ed.on_send = Some(Box::new(move |e| {
        sink.borrow_mut().push(e.clone());
        Ok("sent".into())
    }));
    press(&mut ed, KeyCode::Char('k'), Mods::ALT);
    press(&mut ed, KeyCode::Char('r'), Mods::NONE);
    {
        let g = got.borrow();
        assert_eq!(g.len(), 1);
        assert!(g[0].ask.as_deref().is_some_and(|a| a.contains("Rewrite")));
        assert_eq!(
            g[0].selection.as_ref().map(|s| s.text.as_str()),
            Some("one line")
        );
    }
    let mut ed = test_ed("x\n");
    press(&mut ed, KeyCode::Char('k'), Mods::ALT);
    press(&mut ed, KeyCode::Char('e'), Mods::NONE);
    let msg = ed.status_text().unwrap_or_default();
    assert!(msg.contains("Nowhere to ask"), "{msg}");
    assert!(
        msg.contains("send_command"),
        "the message names the key: {msg}"
    );
}

/// **The key bar lists the presets after `M-k`**, so the chord and the menu are one thing:
/// a second key picks, and the labels are the config's own.
#[test]
fn the_key_bar_lists_the_ask_presets_after_m_k() {
    let mut ed = test_ed("x\n");
    press(&mut ed, KeyCode::Char('k'), Mods::ALT);
    let bar = ed.bar_items();
    for label in [
        "explain",
        "fact check",
        "fill the gap",
        "rewrite",
        "Ask…",
        "Clear marks",
    ] {
        assert!(
            bar.iter().any(|(_, t)| t == label),
            "{label} is not in the bar: {bar:?}"
        );
    }
    assert!(
        bar.iter().any(|(k, t)| k == "f" && t == "fact check"),
        "the preset's own key: {bar:?}"
    );
    // A prefixed key is abandonable, as every other prefix is.
    assert!(ed.pending_card().is_some() || ed.card_due().is_some());
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert!(
        ed.bar_items().iter().any(|(k, _)| k == "M-k"),
        "the bar names M-k"
    );
    // The notation setting spells what it shows; the keys themselves do not change.
    ed.config.notation = crate::keymap::Notation::Nano;
    assert!(
        ed.bar_items().iter().any(|(k, _)| k == "M-K"),
        "nano's spelling"
    );
}

/// **With no mark the target is the paragraph in prose and the line in code**, which is
/// what an ask is about when the reader has only put the cursor somewhere.
#[test]
fn with_no_mark_an_ask_targets_the_paragraph_or_the_line() {
    use crate::ask::AskEvent;
    use std::cell::RefCell;
    use std::rc::Rc;
    let got: Rc<RefCell<Vec<AskEvent>>> = Rc::default();
    let sink = got.clone();
    let mut ed =
        test_ed("First thing said.\nStill the first.\n\nA second paragraph,\nover two lines.\n");
    ed.on_ask = Some(Box::new(move |e| {
        sink.borrow_mut().push(e.clone());
        Ok("asked".into())
    }));
    ed.bs_mut().cursor = Pos { row: 3, col: 4 };
    press(&mut ed, KeyCode::Char('k'), Mods::ALT);
    press(&mut ed, KeyCode::Char('e'), Mods::NONE);
    {
        let g = got.borrow();
        let s = g[0].send.selection.as_ref().expect("the paragraph");
        assert_eq!(s.text, "A second paragraph,\nover two lines.");
        assert_eq!((s.start.line, s.start.column), (4, 1));
        assert_eq!((s.end.line, s.end.column), (5, 16));
        assert_eq!(g[0].send.cursor.line, 4, "the cursor stays where it was");
    }
    // A code buffer asks about its line, not the block around it.
    let mut ed = test_ed("fn a() {\n    body();\n}\n");
    ed.bs_mut().buf.name = Some(PathBuf::from("/tmp/rano_ask_target.rs"));
    let got: Rc<RefCell<Vec<AskEvent>>> = Rc::default();
    let sink = got.clone();
    ed.on_ask = Some(Box::new(move |e| {
        sink.borrow_mut().push(e.clone());
        Ok("asked".into())
    }));
    ed.bs_mut().cursor = Pos { row: 1, col: 4 };
    press(&mut ed, KeyCode::Char('k'), Mods::ALT);
    press(&mut ed, KeyCode::Char('e'), Mods::NONE);
    let g = got.borrow();
    let s = g[0].send.selection.as_ref().expect("the line");
    assert_eq!(s.text, "    body();");
    assert_eq!((s.start.line, s.start.column), (2, 1));
    assert_eq!((s.end.line, s.end.column), (2, 12));
}

/// **A scrollbar says where the viewport sits, and only when there is anywhere to sit.**
#[test]
fn a_scrollbar_marks_the_viewports_place_and_a_press_jumps() {
    let text: String = (0..100).map(|i| format!("line {i}\n")).collect();
    let mut ed = test_ed(&text);
    ed.wrap = false;
    ed.show_line_numbers = false;
    ed.text_w = 40;
    ed.text_h = 10;
    let rect = crate::render::Rect::new(0, 0, 40, 14);
    // The thumb is the accent role on the track's own `│`, so the column is read with its
    // style, not for a fatter glyph.
    let accent = crate::render::Style::of(crate::style::Role::UserAccent);
    let col = |buf: &crate::render::Buffer| -> Vec<bool> {
        (0..10)
            .map(|r| {
                buf.cell(39, 1 + r as u16)
                    .map(|c| c.style == accent)
                    .unwrap_or(false)
            })
            .collect()
    };
    // At the top: the thumb is the first rows, the rest track.
    let mut buf = crate::render::Buffer::empty(rect);
    crate::ui::draw_in(&mut buf, rect, &ed);
    let at_top = col(&buf);
    assert!(at_top[0], "the thumb at the head: {at_top:?}");
    assert!(
        at_top.iter().any(|t| !t),
        "track below the thumb: {at_top:?}"
    );
    assert_eq!(ed.scroll_total(10), 100, "buffer rows, wrap off");
    // At the bottom: the thumb is the last rows.
    ed.bs_mut().scroll = 90;
    let mut buf = crate::render::Buffer::empty(rect);
    crate::ui::draw_in(&mut buf, rect, &ed);
    let at_bot = col(&buf);
    assert!(
        *at_bot.last().expect("rows"),
        "the thumb at the foot: {at_bot:?}"
    );
    // A file that fits has no scrollbar at all: the column is blank, thumb and track both.
    let mut small = test_ed("one\ntwo\n");
    small.wrap = false;
    small.show_line_numbers = false;
    small.text_w = 40;
    small.text_h = 10;
    let mut buf = crate::render::Buffer::empty(rect);
    crate::ui::draw_in(&mut buf, rect, &small);
    let blank: String = (0..10)
        .map(|r| {
            buf.cell(39, 1 + r as u16)
                .map(|c| c.symbol.clone())
                .unwrap_or_default()
        })
        .collect();
    assert_eq!(blank, "          ", "nothing to scroll");
    // A press low in the column jumps near the end, and the cursor stays where it was: the
    // scrollbar is the view's, not the text's.
    let mut ed = test_ed(&text);
    ed.wrap = false;
    ed.show_line_numbers = false;
    ed.text_w = 40;
    ed.text_h = 10;
    let cursor_was = ed.bs().cursor;
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 10, 39)));
    assert_eq!(
        ed.bs().cursor,
        cursor_was,
        "the text's cursor does not move"
    );
    assert!(ed.bs().scroll >= 70, "jumped low: {}", ed.bs().scroll);
    assert!(
        ed.bs().scroll <= 90,
        "and not past the end: {}",
        ed.bs().scroll
    );
    // The column next to it is still a click into the text.
    let mut ed = test_ed(&text);
    ed.wrap = false;
    ed.show_line_numbers = false;
    ed.text_w = 40;
    ed.text_h = 10;
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 2, 38)));
    assert_eq!(ed.bs().cursor.row, 1, "one row into the text");
}

/// **Under wrap the scrollbar counts visual rows**, so a long line is several of them
/// and the thumb says where the view is in what is on screen, not in the file's rows.
#[test]
fn a_scrollbar_counts_visual_rows_under_wrap() {
    let mut ed = test_ed(&format!("{}\n", "x".repeat(800)));
    ed.wrap = true;
    ed.show_line_numbers = false;
    ed.text_w = 40;
    ed.text_h = 10;
    ed.ensure_wrap_prefix();
    assert!(
        ed.scroll_total(10) > 5,
        "200 cols in a 40-col view is several rows"
    );
    let max = ed.max_scroll(10);
    assert_eq!(max, ed.scroll_total(10) - 10);
    // And jumping works in those rows too.
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 10, 39)));
    assert!(ed.bs().scroll > 0, "in visual rows: {}", ed.bs().scroll);
    assert!(ed.bs().scroll <= max, "bounded: {}", ed.bs().scroll);
}

/// **A preview gets one too** - a rendered view scrolls as much as a file does.
#[test]
fn a_preview_has_a_scrollbar() {
    let text: String = (0..60).map(|i| format!("para {i}\n\n")).collect();
    let mut ed = named_ed(&text, "notes.md");
    ed.text_w = 40;
    ed.text_h = 10;
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    let v = ed.diff_view.as_ref().unwrap();
    assert!(
        v.lines.len() > crate::diffview::body_rows(10),
        "more than a view"
    );
    let rect = crate::render::Rect::new(0, 0, 40, 14);
    let mut buf = crate::render::Buffer::empty(rect);
    crate::ui::draw_in(&mut buf, rect, &ed);
    // Thumb and track, told apart by the accent role on the same glyph.
    let accent = crate::render::Style::of(crate::style::Role::UserAccent);
    let col: Vec<bool> = (0..9)
        .map(|r| {
            buf.cell(39, 2 + r as u16)
                .map(|c| c.style == accent)
                .unwrap_or(false)
        })
        .collect();
    assert!(
        col.contains(&true) && col.contains(&false),
        "thumb and track: {col:?}"
    );
}

/// **A preview's text is selectable with the mouse**, and letting go puts *that* text — the
/// rendered text, not the buffer's — on the clipboard.
#[test]
fn a_mouse_drag_in_a_markdown_preview_copies_the_rendered_text() {
    let text = "# Title\n\nSome prose here.\n\n- a bullet\n";
    let mut ed = named_ed(text, "notes.md");
    ed.text_w = 60;
    ed.text_h = 20;
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    assert!(ed.diff_view.is_some(), "a markdown preview");
    let rows = picture_rows(&ed);
    let line = rows
        .iter()
        .position(|r| r.contains("Some prose here."))
        .unwrap_or_else(|| panic!("{rows:?}"));
    // The view's first row is the text area's first row, and the prose starts at the grid's
    // margin.
    let m = ed.text_grid().1 as u16;
    let pane_row = (crate::editor::Chrome::default().top() as usize + line) as u16;
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), pane_row, m)));
    assert!(ed.handle_mouse(me(MouseKind::Drag(MouseButton::Left), pane_row, m + 4)));
    ed.handle_mouse(me(MouseKind::Release(MouseButton::Left), pane_row, m + 4));
    assert_eq!(
        ed.take_clipboard().as_deref(),
        Some("Some"),
        "the rendered characters the drag covered"
    );
    // A click with no drag clears it, and queues nothing.
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), pane_row, 2)));
    ed.handle_mouse(me(MouseKind::Release(MouseButton::Left), pane_row, 2));
    assert!(ed.take_clipboard().is_none());
    assert_eq!(ed.diff_view.as_ref().unwrap().sel, None);
}

/// **The selection is drawn where it was made** — on the view's rendered line, in the theme's
/// selection look, on top of the syntax styles.
#[test]
fn a_preview_selection_is_painted() {
    let text = "# Title\n\nSome prose here.\n";
    let mut ed = named_ed(text, "notes.md");
    ed.text_w = 60;
    ed.text_h = 20;
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    let rows = picture_rows(&ed);
    let line = rows
        .iter()
        .position(|r| r.contains("prose"))
        .expect("the prose line");
    let m = ed.text_grid().1;
    let v = ed.diff_view.as_mut().unwrap();
    // The prose is indented by the grid's margin; the selection is in the view's own coordinates.
    v.sel = Some((
        crate::diffview::ViewPos { line, col: m + 5 },
        crate::diffview::ViewPos { line, col: m + 10 },
    ));
    let rect = crate::render::Rect::new(0, 0, 60, 26);
    let mut buf = crate::render::Buffer::empty(rect);
    crate::ui::draw_in(&mut buf, rect, &ed);
    let pane_row = (crate::editor::Chrome::default().top() as usize + line) as u16;
    let sel = crate::render::Style::of(crate::style::Role::Selection);
    // The selected chars are at `m + 5 .. m + 10` in the rendered line, and the line is drawn
    // from the pane's first column, so the cell is at that x.
    let inside = buf
        .cell(m as u16 + 6, pane_row)
        .expect("a cell")
        .style
        .clone();
    assert_eq!(inside, sel, "the selected cell wears the selection style");
    let outside = buf
        .cell(m as u16 + 1, pane_row)
        .expect("a cell")
        .style
        .clone();
    assert_ne!(outside, sel, "the rest of the line does not");
}

/// **M-6 in a preview copies the selection** and says so; with nothing selected it says that
/// instead of copying a line nobody can see.
#[test]
fn m_six_copies_a_preview_selection() {
    let text = "# Title\n\nSome prose here.\n";
    let mut ed = named_ed(text, "notes.md");
    ed.text_w = 60;
    ed.text_h = 20;
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    press(&mut ed, KeyCode::Char('6'), Mods::ALT);
    assert!(
        ed.status_text().unwrap().contains("Nothing selected"),
        "{:?}",
        ed.status_text()
    );
    let rows = picture_rows(&ed);
    let line = rows
        .iter()
        .position(|r| r.contains("prose"))
        .expect("the prose line");
    let m = ed.text_grid().1;
    let v = ed.diff_view.as_mut().unwrap();
    v.sel = Some((
        crate::diffview::ViewPos { line, col: m },
        crate::diffview::ViewPos { line, col: m + 4 },
    ));
    press(&mut ed, KeyCode::Char('6'), Mods::ALT);
    assert_eq!(ed.take_clipboard().as_deref(), Some("Some"));
}

/// **A picture has no text to select**: a drag over it does nothing rather than selecting
/// placeholder cells.
#[test]
fn a_picture_view_takes_no_selection() {
    let d = temp_dir("view_picture_sel");
    let file = d.0.join("sun.png");
    write_png(&file, SUN_PNG_W, SUN_PNG_H);
    let mut ed = test_ed("");
    ed.text_w = 60;
    ed.text_h = 20;
    ed.images = true;
    assert!(ed.open_at(&file, 1, None).is_ok());
    assert!(ed.diff_view.is_some());
    assert!(!ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 2, 1)));
    assert_eq!(ed.diff_view.as_ref().unwrap().sel, None);
}

#[test]
fn m_p_on_plain_text_says_there_is_nothing_to_render() {
    let mut ed = test_ed("just text");
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    assert!(ed.diff_view.is_none());
    assert!(ed.status_text().unwrap().starts_with("Nothing to render"));
}

#[test]
fn a_timestamp_only_change_says_so_in_the_diff() {
    let d = temp_dir("ext_touch");
    let f = d.0.join("f.txt");
    fs::write(&f, "one\n").unwrap();
    let mut ed = Editor::new(Buffer::from_file(&f).unwrap(), config::Config::default());
    let later = std::time::SystemTime::now() + Duration::from_secs(60);
    fs::File::options()
        .write(true)
        .open(&f)
        .unwrap()
        .set_modified(later)
        .unwrap();
    ed.save_to(f.clone());
    assert_eq!(prompt_kind(&ed), Some(PromptKind::ConfirmExternal));
    press(&mut ed, KeyCode::Char('d'), Mods::NONE);
    assert!(ed.diff_view.is_none());
    assert_eq!(prompt_kind(&ed), Some(PromptKind::ConfirmExternal));
    assert!(
        ed.status_text()
            .unwrap()
            .contains("only the file's timestamp")
    );
}

fn press_text(ed: &mut Editor, s: &str) {
    for c in s.chars() {
        press(ed, KeyCode::Char(c), Mods::NONE);
    }
}

fn replace_via_prompt(ed: &mut Editor, find: &str, with: &str, answer: char) {
    press(ed, KeyCode::Char('4'), Mods::CTRL);
    press_text(ed, find);
    press(ed, KeyCode::Enter, Mods::NONE);
    press_text(ed, with);
    press(ed, KeyCode::Enter, Mods::NONE);
    press(ed, KeyCode::Char(answer), Mods::NONE);
}

#[test]
fn undo_types_coalesce() {
    let mut ed = test_ed("");
    press_text(&mut ed, "abc");
    assert_eq!(lines(&ed), vec!["abc"]);
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec![""]);
}

#[test]
fn undo_backspace_run() {
    let mut ed = test_ed("ab");
    press(&mut ed, KeyCode::End, Mods::NONE);
    press(&mut ed, KeyCode::Backspace, Mods::NONE);
    press(&mut ed, KeyCode::Backspace, Mods::NONE);
    assert_eq!(lines(&ed), vec![""]);
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["ab"]);
}

#[test]
fn undo_redo_roundtrip() {
    let mut ed = test_ed("ab");
    press(&mut ed, KeyCode::End, Mods::NONE);
    press(&mut ed, KeyCode::Char('c'), Mods::NONE);
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["ab"]);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 2 });
    press(&mut ed, KeyCode::Char('e'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["abc"]);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 3 });
}

#[test]
fn undo_repeated_cut_coalesce() {
    let mut ed = test_ed("1\n2\n3\n4");
    for _ in 0..3 {
        press(&mut ed, KeyCode::Char('k'), Mods::CTRL);
    }
    assert_eq!(lines(&ed), vec!["4"]);
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["1", "2", "3", "4"]);
}

#[test]
fn undo_partial_then_full_cut() {
    let mut ed = test_ed("hello");
    press(&mut ed, KeyCode::Right, Mods::NONE);
    press(&mut ed, KeyCode::Right, Mods::NONE);
    press(&mut ed, KeyCode::Char('k'), Mods::CTRL);
    assert_eq!(lines(&ed), vec!["he"]);
    press(&mut ed, KeyCode::Char('k'), Mods::CTRL);
    assert_eq!(lines(&ed), vec![""]);
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["hello"]);
}

#[test]
fn undo_paste_roundtrip() {
    let mut ed = test_ed("ab\ncd");
    press(&mut ed, KeyCode::Char('k'), Mods::CTRL);
    press(&mut ed, KeyCode::Char('u'), Mods::CTRL);
    assert_eq!(lines(&ed), vec!["abcd"]);
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["cd"]);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 0 });
    press(&mut ed, KeyCode::Char('e'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["abcd"]);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 2 });
}

#[test]
fn undo_replace_all_one_step() {
    let mut ed = test_ed("aa\naa");
    replace_via_prompt(&mut ed, "aa", "x", 'a');
    assert_eq!(lines(&ed), vec!["x", "x"]);
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["aa", "aa"]);
}

#[test]
fn undo_limit_trims() {
    let mut ed = test_ed("a");
    for _ in 0..600 {
        press(&mut ed, KeyCode::Enter, Mods::NONE);
    }
    // A run of Enters coalesces into one step; the "500 steps max" contract
    // holds either way.
    assert!(ed.bs().undo.len() <= 500);
}

/// A step holds whole rows, so 500 of them is nothing on a short file and gigabytes on a long
/// one: the step count alone bounds no memory a person would call a limit. The byte budget drops
/// the oldest steps and keeps the newest, which are the ones still likely to be undone.
#[test]
fn the_undo_history_is_capped_in_bytes_and_not_only_in_steps() {
    // 200 rows of 5000 characters: one whole-buffer sort snapshots 4 MB before and 4 MB after, so
    // the 64 MiB budget is spent in nine steps while the 500-step cap is nowhere near being hit.
    let text = (0..200)
        .map(|i| format!("{:05}", 200 - i) + &"x".repeat(4995))
        .collect::<Vec<_>>()
        .join("\n");
    let mut ed = test_ed(&text);
    for _ in 0..12 {
        ed.sort_lines();
    }
    let (u, r) = held_bytes(ed.bs());
    assert_eq!(
        (ed.bs().undo_bytes, ed.bs().redo_bytes),
        (u, r),
        "after 12 sorts the figures are {} and {} but the stacks hold {u} and {r}",
        ed.bs().undo_bytes,
        ed.bs().redo_bytes
    );
    assert!(
        ed.bs().undo_bytes <= Editor::UNDO_BYTES,
        "the undo history holds {} bytes, over the {} budget",
        ed.bs().undo_bytes,
        Editor::UNDO_BYTES
    );
    assert!(
        ed.bs().undo.len() < 12,
        "the byte budget dropped nothing: {} steps for {} bytes",
        ed.bs().undo.len(),
        ed.bs().undo_bytes
    );
    // The newest step always stays, so the last edit is still undoable.
    assert!(!ed.bs().undo.is_empty(), "the newest step went too");

    ed.undo();
    assert_eq!(ed.bs().buf.row_count(), 200, "undo lost a row");

    // Undo everything. Each press moves a step from one stack to the other, which is where the
    // figure can be left behind: `push_redo` charges the redo side, and only the pop can clear
    // the undo side.
    for _ in 0..12 {
        ed.undo();
    }
    let (u, r) = held_bytes(ed.bs());
    assert_eq!(
        (ed.bs().undo_bytes, ed.bs().redo_bytes),
        (u, r),
        "after undoing all of it the figures are {} and {} but the stacks hold {u} and {r}",
        ed.bs().undo_bytes,
        ed.bs().redo_bytes
    );
    assert_eq!(ed.bs().redo.len(), 8, "eight kept, eight undoable");
    assert!(ed.bs().undo.is_empty(), "undoing left steps behind");
    assert!(
        ed.bs().redo_bytes <= Editor::UNDO_BYTES,
        "the redo stack holds {} bytes, over budget",
        ed.bs().redo_bytes
    );

    // And back the other way, which is the same move in mirror image.
    for _ in 0..12 {
        ed.redo();
    }
    let (u, r) = held_bytes(ed.bs());
    assert_eq!(
        (ed.bs().undo_bytes, ed.bs().redo_bytes),
        (u, r),
        "after redoing all of it the figures are {} and {} but the stacks hold {u} and {r}",
        ed.bs().undo_bytes,
        ed.bs().redo_bytes
    );
    assert_eq!(ed.bs().undo.len(), 8);
    assert!(ed.bs().redo.is_empty());
}

/// The figure the budget runs on, summed from the steps actually in the two stacks. The budget
/// evicts on the figures `BufferState` keeps, so those must equal this after every move.
fn held_bytes(bs: &BufferState) -> (usize, usize) {
    let undo = bs.undo.iter().map(Editor::step_bytes).sum();
    let redo = bs.redo.iter().map(Editor::step_bytes).sum();
    (undo, redo)
}

/// `undo` pops from one stack and `push_redo` charges the other, so a pop that does not move the
/// figure leaves it counting a step the stack no longer holds. After N cycles the figure is N+1
/// times the step, and the budget starts evicting real history to pay for bytes that are not
/// there - a smaller regression than the one it fixes, and a worse one to find.
#[test]
fn undo_and_redo_move_the_byte_figure_with_the_step() {
    // 50 rows of 2000 characters: one sort step is ~800 KB, far under the budget, so nothing is
    // evicted here and any drift in the figure is the pop's, not the trim's.
    let text = (0..50)
        .map(|i| format!("{:03}", 50 - i) + &"y".repeat(1997))
        .collect::<Vec<_>>()
        .join("\n");
    let mut ed = test_ed(&text);
    ed.sort_lines();
    let one = Editor::step_bytes(ed.bs().undo.back().expect("the sort made a step"));
    assert!(one > 0, "the step holds nothing to count");
    for cycle in 0..6 {
        ed.undo();
        let (u, r) = held_bytes(ed.bs());
        assert_eq!(
            (ed.bs().undo_bytes, ed.bs().redo_bytes),
            (u, r),
            "cycle {cycle} after undo: figures {} and {}, stacks hold {u} and {r}",
            ed.bs().undo_bytes,
            ed.bs().redo_bytes
        );
        ed.redo();
        let (u, r) = held_bytes(ed.bs());
        assert_eq!(
            (ed.bs().undo_bytes, ed.bs().redo_bytes),
            (u, r),
            "cycle {cycle} after redo: figures {} and {}, stacks hold {u} and {r}",
            ed.bs().undo_bytes,
            ed.bs().redo_bytes
        );
    }
    // Six cycles on one step leave one step, counted once, and an empty redo side.
    assert_eq!(ed.bs().undo.len(), 1);
    assert_eq!(ed.bs().undo_bytes, one, "the figure grew with the cycles");
    assert_eq!(ed.bs().redo_bytes, 0, "redo kept a figure it popped");
}

#[test]
fn undo_selection_overwrite() {
    let mut ed = test_ed("abcd");
    press(&mut ed, KeyCode::Right, Mods::NONE);
    press(&mut ed, KeyCode::Char('a'), Mods::ALT);
    press(&mut ed, KeyCode::Right, Mods::NONE);
    press(&mut ed, KeyCode::Right, Mods::NONE);
    press(&mut ed, KeyCode::Char('X'), Mods::NONE);
    assert_eq!(lines(&ed), vec!["aXd"]);
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["abcd"]);
    assert!(ed.bs().mark.is_none());
}

/// A region that is a whole row's content is typed OVER, not into the row next to it.
/// `cut_range` drains the row and `remove_empty_line` then removes the row itself, so the
/// cursor the caller sets to the region's start was left on a row that no longer exists:
/// the character went onto the row that had shifted up.
#[test]
fn typing_over_a_whole_row_leaves_that_row_for_the_character() {
    let mut ed = test_ed("alpha\nbravo charlie\ndelta");
    ed.bs_mut().mark = Some(Pos { row: 1, col: 0 });
    ed.bs_mut().cursor = Pos { row: 1, col: 13 };
    press(&mut ed, KeyCode::Char('x'), Mods::NONE);
    assert_eq!(lines(&ed), vec!["alpha", "x", "delta"]);
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 1 });
}

/// The same on the last row, where the stale index is past the end of the buffer: the
/// character was dropped by `insert_char`'s bounds guard and the next `^K` read a row that
/// is not there and panicked.
#[test]
fn typing_over_the_last_row_s_content_keeps_the_cursor_inside_the_buffer() {
    let mut ed = test_ed("alpha\nbravo");
    ed.bs_mut().mark = Some(Pos { row: 1, col: 0 });
    ed.bs_mut().cursor = Pos { row: 1, col: 5 };
    press(&mut ed, KeyCode::Char('a'), Mods::NONE);
    assert_eq!(lines(&ed), vec!["alpha", "a"]);
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 1 });
    // The panic was one key away.
    press(&mut ed, KeyCode::Char('k'), Mods::CTRL);
    assert_eq!(lines(&ed), vec!["alpha"]);
}

/// `^K` over the same region does mean the row goes, but the cursor still has to land on a
/// row that exists: it was left on the one the cut removed.
#[test]
fn cutting_a_region_that_ends_the_buffer_leaves_the_cursor_on_a_row() {
    let mut ed = test_ed("alpha\nbravo");
    ed.bs_mut().mark = Some(Pos { row: 1, col: 0 });
    ed.bs_mut().cursor = Pos { row: 1, col: 5 };
    press(&mut ed, KeyCode::Char('k'), Mods::CTRL);
    assert_eq!(lines(&ed), vec!["alpha"]);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 5 });
    press(&mut ed, KeyCode::Char('k'), Mods::CTRL);
    assert_eq!(lines(&ed), vec![""]);
}

/// The mark is not part of an edit, so a Backspace that joins rows leaves it naming the row
/// that went. Ordered against the caret before being clamped, the region ran backwards and
/// `cut_range` asked its row for characters 13 through 0.
#[test]
fn a_mark_left_behind_by_a_join_is_a_region_the_buffer_still_has() {
    let mut ed = test_ed("alpha\nbravo charlie\ndelta");
    press(&mut ed, KeyCode::Down, Mods::NONE);
    press(&mut ed, KeyCode::Down, Mods::NONE);
    press(&mut ed, KeyCode::Char('a'), Mods::ALT);
    press(&mut ed, KeyCode::Backspace, Mods::NONE);
    assert_eq!(lines(&ed), vec!["alpha", "bravo charliedelta"]);
    // The mark names the start of what was row 2, now the middle of row 1, so the region from
    // it to the caret is `bravo charlie` and typing replaces exactly that.
    press(&mut ed, KeyCode::Char('x'), Mods::NONE);
    assert_eq!(lines(&ed), vec!["alpha", "xdelta"]);
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 1 });
}

#[test]
fn select_all_then_cut_takes_the_whole_buffer() {
    let mut ed = test_ed("alpha\nbravo\ncharlie");
    press(&mut ed, KeyCode::Char('/'), Mods::ALT);
    assert_eq!(ed.bs().mark, Some(Pos { row: 0, col: 0 }));
    assert_eq!(ed.bs().cursor, Pos { row: 2, col: 7 });
    assert_eq!(
        ed.selection_text().as_deref(),
        Some("alpha\nbravo\ncharlie\n"),
        "every row, each with the newline that ends it"
    );
    press(&mut ed, KeyCode::Char('k'), Mods::CTRL);
    assert_eq!(lines(&ed), vec![""], "the whole buffer was cut");
    assert_eq!(ed.cut.len(), 3);
    assert!(ed.cut_line, "pasting it back puts the rows back");
}

/// The last row is the one a file ends without a newline after, so its selection is the
/// characters and nothing more: a newline there would be a character the file does not have.
#[test]
fn select_line_on_the_last_row_is_exactly_its_characters() {
    let mut ed = test_ed("alpha\nbravo\ncharlie");
    press(&mut ed, KeyCode::Down, Mods::NONE);
    press(&mut ed, KeyCode::Down, Mods::NONE);
    press(&mut ed, KeyCode::Char('l'), Mods::CTRL);
    assert_eq!(ed.bs().mark, Some(Pos { row: 2, col: 0 }));
    assert_eq!(ed.bs().cursor, Pos { row: 2, col: 7 });
    assert_eq!(ed.selection_text().as_deref(), Some("charlie"));
    press(&mut ed, KeyCode::Char('6'), Mods::ALT);
    assert_eq!(ed.cut, vec!["charlie".chars().collect::<Vec<char>>()]);
}

#[test]
fn select_line_from_the_middle_of_a_row_takes_the_row_whole() {
    let mut ed = test_ed("alpha\nbravo tango\ncharlie");
    ed.bs_mut().cursor = Pos { row: 1, col: 3 };
    press(&mut ed, KeyCode::Char('l'), Mods::CTRL);
    assert_eq!(ed.bs().mark, Some(Pos { row: 1, col: 0 }));
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 11 });
    assert_eq!(ed.selection_text().as_deref(), Some("bravo tango"));
    press(&mut ed, KeyCode::Char('k'), Mods::CTRL);
    assert_eq!(lines(&ed), vec!["alpha", "charlie"], "the row went whole");
}

#[test]
fn select_all_in_an_empty_buffer_marks_a_region_with_nothing_in_it() {
    let mut ed = test_ed("");
    press(&mut ed, KeyCode::Char('/'), Mods::ALT);
    assert_eq!(ed.bs().mark, Some(Pos { row: 0, col: 0 }));
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 0 });
    assert_eq!(ed.selection_text(), None, "nothing lies between them");
    press(&mut ed, KeyCode::Char('k'), Mods::CTRL);
    assert_eq!(lines(&ed), vec![""], "and a cut leaves the one empty row");
}

/// The mark a select sets is a position no edit owns: a Backspace that joins the row away
/// leaves it naming a row the buffer no longer has, and only clamping it first keeps the
/// region inside the text.
#[test]
fn a_select_then_a_shrinking_edit_cuts_the_region_the_buffer_still_has() {
    let mut ed = test_ed("alpha\nbravo\ncharlie delta");
    press(&mut ed, KeyCode::Down, Mods::NONE);
    press(&mut ed, KeyCode::Down, Mods::NONE);
    press(&mut ed, KeyCode::Char('l'), Mods::CTRL);
    press(&mut ed, KeyCode::Home, Mods::NONE);
    press(&mut ed, KeyCode::Backspace, Mods::NONE);
    assert_eq!(lines(&ed), vec!["alpha", "bravocharlie delta"]);
    assert_eq!(ed.bs().mark, Some(Pos { row: 2, col: 0 }), "past the end");
    press(&mut ed, KeyCode::Char('k'), Mods::CTRL);
    assert_eq!(lines(&ed), vec!["alpha", "charlie delta"]);
}

#[test]
fn typing_over_select_all_replaces_the_whole_buffer() {
    let mut ed = test_ed("alpha\nbravo");
    press(&mut ed, KeyCode::Char('/'), Mods::ALT);
    press_text(&mut ed, "new");
    assert_eq!(lines(&ed), vec!["new"]);
}

#[test]
fn typing_over_the_selected_line_replaces_exactly_that_row() {
    let mut ed = test_ed("alpha\nbravo\ncharlie");
    press(&mut ed, KeyCode::Down, Mods::NONE);
    press(&mut ed, KeyCode::Char('l'), Mods::CTRL);
    press_text(&mut ed, "X");
    assert_eq!(lines(&ed), vec!["alpha", "X", "charlie"]);
}

/// Undo clamps the caret and not the mark, so a step that shortened the buffer left the mark
/// pointing past the text that is back: the next region was measured from a column the row
/// does not have.
#[test]
fn undo_clamps_the_mark_to_the_text_that_is_left() {
    let mut ed = test_ed("alpha");
    press(&mut ed, KeyCode::End, Mods::NONE);
    press_text(&mut ed, "abc");
    assert_eq!(lines(&ed), vec!["alphaabc"]);
    press(&mut ed, KeyCode::Char('a'), Mods::ALT);
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["alpha"]);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 5 });
    assert_eq!(
        ed.bs().mark,
        Some(Pos { row: 0, col: 5 }),
        "the mark was left past the row's end"
    );
}

#[test]
fn undo_delete_selection() {
    let mut ed = test_ed("abcd");
    press(&mut ed, KeyCode::Right, Mods::NONE);
    press(&mut ed, KeyCode::Char('a'), Mods::ALT);
    press(&mut ed, KeyCode::Right, Mods::NONE);
    press(&mut ed, KeyCode::Right, Mods::NONE);
    press(&mut ed, KeyCode::Backspace, Mods::NONE);
    assert_eq!(lines(&ed), vec!["ad"]);
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["abcd"]);
}

#[test]
fn undo_newline_join() {
    let mut ed = test_ed("ab");
    press(&mut ed, KeyCode::End, Mods::NONE);
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    press(&mut ed, KeyCode::Backspace, Mods::NONE);
    assert_eq!(lines(&ed), vec!["ab"]);
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["ab", ""]);
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["ab"]);
}

/// ^R (do_read) on an empty buffer replaces it; undo restores the empty buffer.
#[test]
fn undo_read_empty_replace() {
    let d = temp_dir("read_undo");
    let src = d.0.join("in.txt");
    fs::write(&src, "x\ny\n").unwrap();
    let mut ed = test_ed("");
    press(&mut ed, KeyCode::Char('r'), Mods::CTRL);
    press_text(&mut ed, &src.display().to_string());
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(lines(&ed), vec!["x", "y"]);
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec![""]);
}

/// `^R` into a buffer that already has text keeps that buffer's EOL style and
/// encoding. A save writes the whole buffer in one style, so adopting the inserted
/// file's would rewrite every line ending and re-encode every byte already there.
#[test]
fn read_into_a_non_empty_buffer_keeps_its_shape() {
    let d = temp_dir("read_shape");
    let host = d.0.join("host.txt");
    let guest = d.0.join("guest.txt");
    fs::write(&host, "one\r\ntwo\r\n").unwrap();
    // Not valid UTF-8: `read_file` detects this one as windows-1252.
    fs::write(&guest, b"caf\xe9\n").unwrap();
    let mut ed = Editor::new(Buffer::from_file(&host).unwrap(), config::Config::default());
    assert!(ed.bs().buf.crlf, "the host file read as CRLF");
    assert_eq!(ed.bs().buf.encoding, crate::encoding::Encoding::Utf8);

    ed.do_read(guest.display().to_string());
    assert!(
        ed.bs().buf.crlf,
        "^R took the inserted file's EOL style and would rewrite the buffer's"
    );
    assert_eq!(
        ed.bs().buf.encoding,
        crate::encoding::Encoding::Utf8,
        "^R took the inserted file's encoding and would re-encode the buffer"
    );
    assert_eq!(lines(&ed), vec!["café", "one", "two"]);
}

/// Into an empty buffer there is no shape to keep, so the file's wins - the same
/// detection a fresh open gets.
#[test]
fn read_into_an_empty_buffer_takes_the_files_shape() {
    let d = temp_dir("read_shape_empty");
    let guest = d.0.join("guest.txt");
    fs::write(&guest, "three\r\nfour\r\n").unwrap();
    let mut ed = test_ed("");
    assert!(!ed.bs().buf.crlf);
    ed.do_read(guest.display().to_string());
    assert!(
        ed.bs().buf.crlf,
        "an empty buffer did not take the file's EOL"
    );
    assert_eq!(lines(&ed), vec!["three", "four"]);
}

/// `C-j` keeps the paragraph's indent on every row it writes. `split_whitespace`
/// collects the words and drops the leading run, so without putting it back an
/// indented note justifies flat against the margin.
#[test]
fn justify_keeps_the_indent() {
    let mut ed = test_ed("    aaa bbb ccc ddd eee fff ggg hhh iii jjj");
    ed.text_w = 30;
    ed.justify();
    assert_eq!(
        lines(&ed),
        vec!["    aaa bbb ccc ddd eee fff", "    ggg hhh iii jjj"]
    );
}

/// The wrap is measured in display columns, not chars: a CJK word is two columns
/// per character, so counting chars lets a justified line run past the pane.
#[test]
fn justify_wraps_by_display_columns() {
    let mut ed = test_ed("日本語語語 日本語語語 日本語語語 日本語語語");
    ed.text_w = 30;
    ed.justify();
    let rows = lines(&ed);
    assert_eq!(rows.len(), 2, "the wrap counted chars: {rows:?}");
    for r in &rows {
        let cols = crate::width::width(&r.chars().collect::<Vec<char>>(), ed.config.tab_width);
        assert!(cols <= 28, "{r} is {cols} columns wide, the limit is 28");
    }
}

#[test]
fn undo_redo_after_new_edit() {
    let mut ed = test_ed("ab");
    press(&mut ed, KeyCode::End, Mods::NONE);
    press(&mut ed, KeyCode::Char('c'), Mods::NONE);
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    press(&mut ed, KeyCode::Char('x'), Mods::NONE);
    assert_eq!(lines(&ed), vec!["abx"]);
    press(&mut ed, KeyCode::Char('e'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["abx"]);
}

#[test]
fn replace_all_from_cursor_and_no_overlap() {
    let mut ed = test_ed("aaa");
    replace_via_prompt(&mut ed, "aa", "b", 'a');
    assert_eq!(lines(&ed), vec!["ba"]);
    assert_eq!(ed.replace_count, 1);
}

#[test]
fn replace_all_multiline() {
    let mut ed = test_ed("aa\naa\naa");
    replace_via_prompt(&mut ed, "aa", "x", 'a');
    assert_eq!(ed.replace_count, 3);
    assert_eq!(ed.bs().cursor, Pos { row: 2, col: 1 });
    assert_eq!(lines(&ed), vec!["x", "x", "x"]);
}

#[test]
fn replace_all_drift() {
    let mut ed = test_ed("aaaa");
    replace_via_prompt(&mut ed, "aa", "bbb", 'a');
    assert_eq!(lines(&ed), vec!["bbbbbb"]);
    assert_eq!(ed.replace_count, 2);
}

/// Answering every match has to end the replace. `Buffer::find_next` wraps, so the
/// scan handed the first match back and asked again, forever - only Esc got out.
/// The walk starts at the first match after the caret (`find_next` ignores the one
/// the caret sits on), wraps through the earlier ones, and ends when it comes back.
#[test]
fn interactive_replace_ends_after_the_last_match() {
    let mut ed = test_ed("aa\naa\naa");
    press(&mut ed, KeyCode::Char('4'), Mods::CTRL);
    press_text(&mut ed, "aa");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    press(&mut ed, KeyCode::Enter, Mods::NONE); // replace with nothing
    for (i, asked) in [(1usize, 1usize), (2, 2), (0, 3)] {
        assert_eq!(prompt_kind(&ed), Some(PromptKind::ReplaceAsk));
        assert_eq!(
            ed.replace_pos,
            Some(Pos { row: i, col: 0 }),
            "ask {asked} landed on the wrong match"
        );
        press(&mut ed, KeyCode::Char('n'), Mods::NONE);
    }
    assert!(ed.replace.is_none(), "the replace never ended");
    assert!(ed.prompt.is_none(), "an ask is still up");
    assert_eq!(lines(&ed), vec!["aa", "aa", "aa"]);
    assert!(
        ed.status_text().unwrap().starts_with("Replaced 0"),
        "{:?}",
        ed.status_text()
    );
}

/// The same walk answering yes every time: each match is asked about once and
/// changed once, then the count says so.
#[test]
fn interactive_replace_yes_all_asks_each_match_once() {
    let mut ed = test_ed("aa\naa\naa");
    press(&mut ed, KeyCode::Char('4'), Mods::CTRL);
    press_text(&mut ed, "aa");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    press_text(&mut ed, "x");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    for _ in 0..3 {
        assert_eq!(prompt_kind(&ed), Some(PromptKind::ReplaceAsk));
        press(&mut ed, KeyCode::Char('y'), Mods::NONE);
    }
    assert_eq!(lines(&ed), vec!["x", "x", "x"]);
    assert_eq!(ed.replace_count, 3);
    assert!(ed.replace.is_none(), "the replace never ended");
    assert!(
        ed.status_text().unwrap().starts_with("Replaced 3"),
        "{:?}",
        ed.status_text()
    );
}

/// A `y` destroys the match it lands on, so a walk that remembers only where it began
/// never comes back to that position and asks the rest forever. Answering some yes and
/// some no is the ordinary case, and it has to end too: yes at `(1,0)`, no at `(2,0)`,
/// yes at `(0,0)`, and the scan is back at the `(2,0)` the operator already declined.
#[test]
fn interactive_replace_ends_after_a_yes_as_well_as_a_no() {
    let mut ed = test_ed("aa\naa\naa");
    press(&mut ed, KeyCode::Char('4'), Mods::CTRL);
    press_text(&mut ed, "aa");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    press_text(&mut ed, "x");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    for a in ['y', 'n', 'y'] {
        assert_eq!(prompt_kind(&ed), Some(PromptKind::ReplaceAsk));
        press(&mut ed, KeyCode::Char(a), Mods::NONE);
    }
    assert!(
        ed.replace.is_none(),
        "the walk asked a declined match again"
    );
    assert_eq!(ed.replace_count, 2);
    assert_eq!(lines(&ed), vec!["x", "x", "aa"]);
}

/// The asked positions move with each edit. A `y` that makes a row longer shifts every
/// match behind it on that row, and the one the walk returns to is the shifted one - so
/// `aa aa` with `aa` to `aaa` is two asks, not a walk that grows the row forever.
#[test]
fn interactive_replace_counts_a_moved_match_as_asked() {
    let mut ed = test_ed("aa aa");
    press(&mut ed, KeyCode::Char('4'), Mods::CTRL);
    press_text(&mut ed, "aa");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    press_text(&mut ed, "aaa");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    for _ in 0..2 {
        assert_eq!(prompt_kind(&ed), Some(PromptKind::ReplaceAsk));
        press(&mut ed, KeyCode::Char('y'), Mods::NONE);
    }
    assert!(
        ed.replace.is_none(),
        "the walk asked a match it had already asked, at its old column"
    );
    assert_eq!(ed.replace_count, 2);
    assert_eq!(lines(&ed), vec!["aaa aaa"]);
}

/// A replacement that re-creates the needle leaves a fresh match one column along every time,
/// so the asked set never sees the same position twice: `ab` to `aab` grew the row by one
/// character per `y` and only `q` ended it. The walk is bounded by the matches the buffer had
/// when it began, which is what makes it end.
#[test]
fn interactive_replace_ends_after_asking_every_match_it_began_with() {
    let mut ed = test_ed("abab");
    press(&mut ed, KeyCode::Char('4'), Mods::CTRL);
    press_text(&mut ed, "ab");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    press_text(&mut ed, "aab");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    for _ in 0..2 {
        assert_eq!(prompt_kind(&ed), Some(PromptKind::ReplaceAsk));
        press(&mut ed, KeyCode::Char('y'), Mods::NONE);
    }
    assert!(
        ed.replace.is_none(),
        "the walk went past where it began and asked again"
    );
    assert_eq!(ed.replace_count, 2);
    assert_eq!(lines(&ed), vec!["aabaab"]);
}

/// Enter at an ask skips this match like `n` does. Before, Enter was neither a letter
/// nor a cancel, so `handle_prompt_key` dropped the prompt and left `self.replace`
/// set: an ask with no prompt and a replace nothing can answer.
#[test]
fn replace_ask_enter_skips_the_match() {
    let mut ed = test_ed("aa\naa");
    press(&mut ed, KeyCode::Char('4'), Mods::CTRL);
    press_text(&mut ed, "aa");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(ed.replace_pos, Some(Pos { row: 1, col: 0 }));
    press(&mut ed, KeyCode::Enter, Mods::NONE); // skip row 1
    assert_eq!(prompt_kind(&ed), Some(PromptKind::ReplaceAsk));
    // Skipped, not sat on: the caret is past the match Enter was answered at.
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 2 });
    assert_eq!(ed.replace_pos, Some(Pos { row: 0, col: 0 }));
    press(&mut ed, KeyCode::Enter, Mods::NONE); // skip row 0, which comes back to row 1
    assert!(ed.replace.is_none(), "the replace never ended");
    assert!(ed.prompt.is_none(), "an ask is still up");
    assert_eq!(lines(&ed), vec!["aa", "aa"]);
}

/// A stray letter still ends the replace, and Backspace or an arrow must not: the
/// ask is a one-key question, and a mis-hit should not lose the walk.
#[test]
fn replace_ask_ignores_editing_keys() {
    let mut ed = test_ed("aa\naa");
    press(&mut ed, KeyCode::Char('4'), Mods::CTRL);
    press_text(&mut ed, "aa");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    let pos = ed.replace_pos;
    press(&mut ed, KeyCode::Backspace, Mods::NONE);
    assert_eq!(prompt_kind(&ed), Some(PromptKind::ReplaceAsk));
    assert_eq!(ed.replace_pos, pos, "Backspace moved the ask");
    press(&mut ed, KeyCode::Down, Mods::NONE);
    assert_eq!(prompt_kind(&ed), Some(PromptKind::ReplaceAsk));
    assert_eq!(ed.replace_pos, pos, "an arrow moved the ask");
    assert_eq!(lines(&ed), vec!["aa", "aa"]);
}

// didChange is debounced: the flag clears only after the 300 ms window.

#[test]
fn lsp_flush_debounce() {
    let mut ed = test_ed("");
    let now = Instant::now();
    ed.insert_char('x');
    assert!(ed.bs().lsp_dirty);
    ed.lsp_flush(now + Duration::from_millis(100));
    assert!(ed.bs().lsp_dirty, "inside the window the flag must survive");
    ed.lsp_flush(now + Duration::from_millis(400));
    assert!(!ed.bs().lsp_dirty, "no client attached: flag still cleared");
    assert_eq!(ed.bs().lsp_last_send, now + Duration::from_millis(400));
}

/// A dead server with no span: the ordinary state after rust-analyzer stops on a large
/// file. The whole-document path must not be rebuilt on every tick - that rebuild is the
/// cost this branch exists to remove - while the flag and the span still survive so a
/// server that comes back is owed the change.
#[test]
fn a_dead_server_with_no_span_backs_off_rather_than_rebuilding_every_tick() {
    let p = "/tmp/rano_lsp_dead_nospan.rs";
    let (mut ed, _asked, _answers) = lsp_ed("one\ntwo\nthree\n", p);
    ed.bs().lsp.as_ref().unwrap().died_for_test("gone");
    // An edit that cannot name its rows leaves no span, so only the whole document could
    // go: the expensive path, and the one a server that cannot write must not be handed.
    ed.edit_invalidate();
    assert!(ed.bs().lsp_span.is_none(), "an unnamed edit leaves no span");
    assert!(ed.bs().lsp_dirty, "and the buffer owes a change");

    let t = Instant::now() + Duration::from_millis(400);
    assert!(!ed.lsp_flush(t), "a server that cannot write takes nothing");
    assert!(ed.bs().lsp_dirty, "the change is still owed");
    assert_eq!(
        ed.bs().lsp_last_send,
        t,
        "the retry clock moved, so the next tick is not a document rebuild"
    );
    assert!(
        !ed.lsp_flush(t + Duration::from_millis(1)),
        "the tick right after is held by the debounce, not by a rebuild"
    );
    assert!(ed.bs().lsp_dirty, "still owed through the backoff");
}

// ---- the didChange stream, applied to a copy, against the buffer ----

/// A server's copy of the document, kept by applying the didChange params the editor
/// actually wrote. Nothing else answers the question a lost edit asks, because a server
/// with the wrong document says nothing and the screen shows the right one.
struct Held {
    doc: String,
    written: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    /// Bytes of `written` already turned into messages.
    seen: usize,
    /// The last version a change carried.
    version: i64,
    /// The text and the range the last change carried, for the assertion that a keystroke
    /// is not a document.
    last_text: String,
    last_lines: (u64, u64),
}

impl Held {
    /// A server that has just been opened with `doc`.
    fn opened(ed: &mut Editor, doc: &str) -> Self {
        let (mut client, written, _def, _tx) = lsp::test_client("file:///t.rs");
        client.opened_with(doc);
        let bs = ed.bs_mut();
        bs.lsp = Some(client);
        bs.lsp_dirty = false;
        bs.lsp_span = Some(lsp::DocSpan::synced(bs.buf.row_count()));
        Self {
            doc: doc.to_string(),
            written,
            seen: 0,
            version: 1,
            last_text: String::new(),
            last_lines: (0, 0),
        }
    }

    /// Apply every message written since the last call, and answer how many of them were
    /// changes: a request for a completion or a definition changes nothing.
    fn catch_up(&mut self) -> usize {
        let bytes = self.written.lock().unwrap().clone();
        let mut at = self.seen;
        let mut changes = 0;
        while let Some(head) = framed(&bytes[at..]) {
            let (len, skip) = head;
            if bytes.len() < at + skip + len {
                break;
            }
            let body = &bytes[at + skip..at + skip + len];
            at += skip + len;
            let v: serde_json::Value = serde_json::from_slice(body).expect("a framed message");
            if v["method"] != "textDocument/didChange" {
                continue;
            }
            changes += 1;
            let version = v["params"]["textDocument"]["version"].as_i64().unwrap();
            assert_eq!(
                version,
                self.version + 1,
                "the version must move by one a change"
            );
            self.version = version;
            let change = &v["params"]["contentChanges"][0];
            let start = change["range"]["start"].clone();
            let end = change["range"]["end"].clone();
            let text = change["text"].as_str().unwrap_or_default();
            self.last_text = text.to_string();
            self.last_lines = (
                start["line"].as_u64().unwrap_or(0),
                end["line"].as_u64().unwrap_or(0),
            );
            let (a, b) = (offset_of(&self.doc, &start), offset_of(&self.doc, &end));
            assert!(a <= b, "a range that runs backwards: {a}..{b} in {change}");
            self.doc.replace_range(a..b, text);
        }
        self.seen = at;
        changes
    }

    /// The invariant as a `Result`, for the property test: `check` is the same question
    /// asked by a script, which can say which step it was.
    fn held(&mut self, ed: &Editor) -> Result<(), String> {
        self.catch_up();
        if ed.bs().lsp_dirty {
            return Ok(());
        }
        let now = ed.bs().buf.text();
        if self.doc != now {
            return Err(format!(
                "server {:?} buffer {now:?}, after the range {:?} carrying {:?}",
                self.doc, self.last_lines, self.last_text
            ));
        }
        Ok(())
    }

    /// The invariant, checked after anything that may have sent: with nothing pending the
    /// server's copy IS the buffer, and with something pending it may differ.
    fn check(&mut self, ed: &Editor) {
        if let Err(e) = self.held(ed) {
            panic!("the server holds another document: {e}");
        }
    }
}

/// `Content-Length` of the message at the start of `bytes`, and how many bytes of header
/// precede its body.
fn framed(bytes: &[u8]) -> Option<(usize, usize)> {
    let at = bytes.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&bytes[..at]).to_string();
    let len = head
        .lines()
        .find_map(|l| l.strip_prefix("Content-Length: "))
        .and_then(|n| n.trim().parse().ok())?;
    Some((len, at + 4))
}

/// An LSP position as a byte offset in `doc`: `character` counts UTF-16 code units of the
/// line, which is what a server reads and where an emoji costs two.
fn offset_of(doc: &str, pos: &serde_json::Value) -> usize {
    let line = pos["line"].as_u64().unwrap_or(0) as usize;
    let character = pos["character"].as_u64().unwrap_or(0);
    let mut at = 0usize;
    for _ in 0..line {
        match doc[at..].find('\n') {
            Some(i) => at += i + 1,
            None => return doc.len(),
        }
    }
    let mut units = 0u64;
    for (i, ch) in doc[at..].char_indices() {
        if units >= character || ch == '\n' {
            return at + i;
        }
        units += ch.len_utf16() as u64;
    }
    doc.len()
}

#[test]
fn the_changes_sent_are_the_document() {
    let text: String = (0..40)
        .map(|i| format!("row {i} of a document nobody read\n"))
        .collect();
    let mut ed = test_ed(&text);
    let mut held = Held::opened(&mut ed, &text);
    let now = Instant::now();

    // One character, one row: the send is a range over that row and not the document.
    // Typing asks for a completion, and the request pushes the change ahead of itself.
    ed.bs_mut().cursor = Pos { row: 0, col: 0 };
    ed.insert_char('Q');
    assert_eq!(held.catch_up(), 1, "one keystroke is one change");
    assert_eq!(
        held.last_lines,
        (0, 1),
        "the change was not one row: {} .. {}",
        held.last_lines.0,
        held.last_lines.1
    );
    assert!(
        held.last_text.len() < 100,
        "a keystroke sent {} bytes of a {} byte document",
        held.last_text.len(),
        text.len()
    );
    held.check(&ed);

    // Two disjoint edits, one send: the union of both, and not one at a time. This is the
    // shape a single "which row changed" field gets wrong, and neither op asks for a
    // completion, so nothing is sent between them.
    ed.bs_mut().cursor = Pos { row: 4, col: 0 };
    ed.newline();
    ed.bs_mut().cursor = Pos { row: 30, col: 0 };
    ed.delete_at();
    assert!(ed.bs().lsp_dirty, "an edit with no send is still owed");
    assert!(ed.lsp_push(now + Duration::from_millis(1)));
    assert_eq!(
        held.catch_up(),
        1,
        "two edits between two sends are one change"
    );
    assert_eq!(
        held.last_lines,
        (4, 30),
        "the union was not the span from the first edit to past the second"
    );
    held.check(&ed);

    // An edit that cannot name its rows: the whole document, and the version with it.
    ed.bs_mut().buf.insert_row(2, "inserted".chars().collect());
    ed.edit_invalidate();
    assert!(ed.lsp_push(now + Duration::from_millis(2)));
    assert_eq!(held.catch_up(), 1);
    assert_eq!(held.doc, ed.bs().buf.text());
    assert_eq!(
        held.last_lines.0, 0,
        "a whole-document send starts at the top"
    );
    ed.undo();
    assert!(ed.lsp_push(now + Duration::from_millis(3)));
    held.check(&ed);

    // A send the server cannot take: nothing goes out and nothing is forgotten.
    let before = held.doc.clone();
    ed.bs().lsp.as_ref().unwrap().died_for_test("gone");
    ed.bs_mut().cursor = Pos { row: 6, col: 0 };
    ed.insert_char('X');
    assert!(
        !ed.lsp_push(now + Duration::from_millis(4)),
        "a dead server took it"
    );
    assert!(
        ed.bs().lsp_dirty,
        "a send that did not go out must stay pending"
    );
    assert_eq!(held.catch_up(), 0);
    assert_eq!(held.doc, before, "a change nobody got changed the copy");

    // A server that is back: it opens with the document as it is, so the difference the
    // dead one never got is not owed to it.
    let live = ed.bs().buf.text();
    held = Held::opened(&mut ed, &live);
    held.check(&ed);
    ed.bs_mut().cursor = Pos { row: 8, col: 3 };
    ed.insert_char('Y');
    ed.lsp_push(now + Duration::from_millis(5));
    assert!(held.catch_up() >= 1);
    held.check(&ed);
}

#[test]
fn the_text_one_range_carries_is_the_rows_and_the_newlines_around_them() {
    // `span_text` is the whole of what a ranged didChange sends, and the newline rule is
    // the one thing in it that is not a copy: a range has to replace the newline that ended
    // its last row, except where it reaches the document's end, and except when it is empty.
    let utf8 = crate::encoding::Encoding::Utf8;
    let buf = Buffer::from_text("ab\ncd\nef", None, utf8);
    assert_eq!(buf.row_count(), 3, "the fixture");
    assert_eq!(buf.text(), "ab\ncd\nef\n");
    // A row with more after it: the newline that ended it is inside the range.
    assert_eq!(crate::lsp_ctrl::span_text(&buf, 1, 2), "cd\n");
    // Up to the document's end, whose own trailing newline comes with the last row.
    assert_eq!(crate::lsp_ctrl::span_text(&buf, 1, 3), "cd\nef\n");
    assert_eq!(crate::lsp_ctrl::span_text(&buf, 0, 3), buf.text());
    // No rows at all: the replacement is nothing, so the range deletes what it covers.
    assert_eq!(crate::lsp_ctrl::span_text(&buf, 3, 3), "");
    // A document whose last row is empty ends without a newline of its own.
    let mut ends_empty = Buffer::from_text("ab", None, utf8);
    ends_empty.set_rows(vec!["ab".chars().collect(), Vec::new()]);
    assert_eq!(ends_empty.text(), "ab\n");
    assert_eq!(crate::lsp_ctrl::span_text(&ends_empty, 0, 2), "ab\n");
    assert_eq!(crate::lsp_ctrl::span_text(&ends_empty, 1, 2), "");
    assert_eq!(crate::lsp_ctrl::span_text(&ends_empty, 2, 2), "");
}

#[test]
fn a_send_after_a_blank_last_row_lands_where_the_server_is() {
    // A one-line file opens as rows ["a"] and its copy ends at (1,0). Enter at the end of
    // the line leaves ["a", ""] - the SAME text, two rows - and from then on the copy's
    // line count and the buffer's row count differ by one. The span's `tail` counts buffer
    // rows, so a range that subtracts it from the copy's rows lands a row early and inserts
    // what it meant to replace.
    let mut ed = test_ed("a");
    let mut held = Held::opened(&mut ed, "a\n");
    let now = Instant::now();
    ed.bs_mut().cursor = Pos { row: 0, col: 1 };
    ed.newline();
    assert_eq!(ed.bs().buf.row_count(), 2, "the fixture leaves a blank row");
    assert_eq!(ed.bs().buf.text(), "a\n", "the text did not change");
    ed.lsp_push(now);
    held.check(&ed);

    // The first edit after it is where the two counts disagree.
    ed.bs_mut().cursor = Pos { row: 0, col: 0 };
    ed.insert_char('x');
    ed.lsp_push(now + Duration::from_millis(1));
    held.check(&ed);
    assert_eq!(
        held.doc, "xa\n",
        "the copy grew a line instead of a character"
    );
}

#[test]
fn any_sequence_of_edits_leaves_the_server_the_document() {
    use proptest::prelude::*;
    use proptest::test_runner::{Config as Runner, TestCaseError, TestRunner};

    // The scripted tests are shapes I thought of. This one is every shape: the empty last
    // row, a join at the end, a row dropped, an undo, and a send after each of them.
    fn an_op() -> impl Strategy<Value = u8> {
        0u8..10
    }

    let mut runner = TestRunner::new(Runner {
        cases: 200,
        ..Runner::default()
    });
    runner
        .run(&prop::collection::vec(an_op(), 1..40), |ops| {
            let mut ed = test_ed("a\nb");
            let doc = ed.bs().buf.text();
            let mut held = Held::opened(&mut ed, &doc);
            for op in ops {
                let rows = ed.bs().buf.row_count();
                let cur = ed.bs().cursor;
                // A position the op can reach, from the op itself, so the sequence is the
                // only thing driving it.
                let row = (op as usize + cur.row) % rows.max(1);
                let col = (op as usize % 3).min(ed.bs().buf.line_len(row));
                ed.bs_mut().cursor = Pos { row, col };
                match op % 8 {
                    0 => ed.insert_char('x'),
                    1 => ed.newline(),
                    2 => ed.backspace(),
                    3 => ed.delete_at(),
                    4 => {
                        // An edit the buffer took and no `WrapEdit` names: the whole
                        // document is owed after it.
                        ed.bs_mut().buf.insert_row(row, vec!['Z']);
                        ed.edit_invalidate();
                    }
                    5 => ed.undo(),
                    6 => ed.delete_at(),
                    _ => {}
                }
                // A send on most steps and not on every third: the throttle is what makes
                // several edits share one span, and a span carrying two edits is the shape a
                // single "which row" field gets wrong.
                if op % 3 != 0 {
                    ed.lsp_push(Instant::now());
                }
                if let Err(e) = held.held(&ed) {
                    return Err(TestCaseError::fail(format!("after op {op}: {e}")));
                }
            }
            Ok(())
        })
        .expect("every sequence of edits leaves the server the document");
}

#[test]
fn a_row_backspace_drops_at_the_end_leaves_the_server_the_document() {
    // The edit whose `WrapEdit` names a row the document no longer has: Backspace on a
    // last row of one character empties it, `Buffer` drops the row, and `removed(at, gone)`
    // still claims a row after `at`. The span then starts at the row count - an empty
    // replacement - and a newline there is a blank line the server keeps for ever.
    let text = "ab\ncd\n";
    let mut ed = test_ed(text);
    let mut held = Held::opened(&mut ed, text);
    let last = ed.bs().buf.row_count() - 1;
    ed.bs_mut().cursor = Pos {
        row: last,
        col: ed.bs().buf.line_len(last),
    };
    ed.backspace(); // "cd" -> "c"
    ed.backspace(); // "c" -> "", and the row goes
    assert_eq!(ed.bs().buf.row_count(), 1, "the fixture drops a row");
    assert!(ed.lsp_push(Instant::now()));
    held.catch_up();
    assert_eq!(
        held.doc,
        ed.bs().buf.text(),
        "the server kept a line the buffer dropped"
    );
    held.check(&ed);
    // And the end it recorded is the document's, so the next send is ranged right.
    ed.bs_mut().cursor = Pos { row: 0, col: 0 };
    ed.insert_char('Z');
    ed.lsp_push(Instant::now());
    held.check(&ed);
}

#[test]
fn the_changes_sent_hold_up_on_a_file_that_is_not_ascii() {
    // A row of Cyrillic and an emoji at the END, where the position a change records as the
    // document's end is a column and not a line start.
    let text = "fn main() {\n    let s = \"привет, мир\";\n    println!(\"{s} 😀\");\n}\n";
    let mut ed = test_ed(text);
    let mut held = Held::opened(&mut ed, text);
    let now = Instant::now();

    // The last row, then a row that is only an emoji: two UTF-16 units per character, so a
    // length counted in chars is wrong by exactly the amount a server would trip over.
    let last = ed.bs().buf.row_count() - 1;
    ed.bs_mut().cursor = Pos { row: last, col: 0 };
    ed.insert_char('😀');
    assert!(ed.lsp_push(now));
    held.check(&ed);

    // A change with no rows after it: the range ends where the document does, which here
    // is inside a line of two-unit characters.
    ed.bs_mut().cursor = Pos {
        row: last,
        col: ed.bs().buf.line_len(last),
    };
    ed.insert_char('!');
    assert!(ed.lsp_push(now + Duration::from_millis(1)));
    held.check(&ed);

    // And the whole document after it, which is where a wrong end position bites: the
    // range starts at the document's start and runs to an end that has to be right.
    ed.bs_mut().buf.insert_row(1, "вставлено".chars().collect());
    ed.edit_invalidate();
    assert!(ed.lsp_push(now + Duration::from_millis(2)));
    held.check(&ed);

    // Typing again sends a range whose end is again the old document's end.
    ed.bs_mut().cursor = Pos { row: 0, col: 0 };
    ed.insert_char('Z');
    ed.lsp_push(now + Duration::from_millis(3));
    held.check(&ed);
}

#[test]
fn a_server_that_wants_the_whole_document_gets_it() {
    let text: String = (0..20).map(|i| format!("line {i}\n")).collect();
    let mut ed = test_ed(&text);
    let mut held = Held::opened(&mut ed, &text);
    // Full sync: the client says so, and one keystroke still carries the document.
    ed.bs_mut().lsp.as_mut().unwrap().full_sync_for_test();
    ed.bs_mut().cursor = Pos { row: 3, col: 0 };
    ed.insert_char('W');
    ed.lsp_push(Instant::now());
    assert_eq!(held.catch_up(), 1);
    let written = held.written.lock().unwrap().clone();
    let (len, skip) = framed(&written).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&written[skip..skip + len]).unwrap();
    assert_eq!(
        v["params"]["contentChanges"][0]["text"].as_str().unwrap(),
        ed.bs().buf.text(),
        "a full-sync server was sent a range"
    );
    held.check(&ed);
}

#[test]
fn a_load_landing_drops_the_pending_span() {
    // A load rewrites rows no edit named: the span must not survive it, or the next change
    // describes rows that are not there any more.
    let text: String = (0..10).map(|i| format!("line {i}\n")).collect();
    let mut ed = test_ed(&text);
    let _held = Held::opened(&mut ed, &text);
    ed.bs_mut().cursor = Pos { row: 2, col: 0 };
    ed.insert_char('k');
    assert!(ed.bs().lsp_span.is_some(), "a keystroke names its row");
    ed.bs_mut().load = Some(
        crate::loader::LoadJob::spawn_from(std::path::PathBuf::from("/dev/null"), 0)
            .expect("a job on /dev/null"),
    );
    ed.load_poll();
    assert!(
        ed.bs().lsp_span.is_none(),
        "a file arriving left a span standing"
    );
}

#[test]
fn lsp_adopt_err_flashes() {
    let mut ed = test_ed("");
    let (tx, rx) = mpsc::channel::<Result<lsp::LspClient, String>>();
    tx.send(Err("boom".to_string())).unwrap();
    ed.bs_mut().lsp_starting = Some(("".to_string(), rx)); // scratch buffer → tag ""
    ed.lsp_poll();
    assert!(ed.bs().lsp.is_none());
    assert!(ed.bs().lsp_starting.is_none());
    let st = ed.status_text().unwrap();
    assert!(st.contains("boom"), "status: {st}");
}

#[test]
fn lsp_adopt_stale_silent() {
    let mut ed = test_ed("");
    let (tx, rx) = mpsc::channel::<Result<lsp::LspClient, String>>();
    tx.send(Err("stale boom".to_string())).unwrap();
    ed.bs_mut().lsp_starting = Some(("/tmp/other.rs".to_string(), rx));
    ed.lsp_poll();
    assert!(ed.bs().lsp.is_none());
    assert!(ed.bs().lsp_starting.is_none());
    assert!(ed.status.is_none(), "stale failure must be silent");
}

// ---------- completion (LSP) ----------

use crate::editor::{
    COMPLETION_DEADLINE, CompletionPopup, DEFINITION_DEADLINE, PendingCompletion, completion_prefix,
};

fn citem(label: &str, kind: u64) -> lsp::CompletionItem {
    lsp::CompletionItem {
        label: label.to_string(),
        kind,
        insert: label.to_string(),
        sort: label.to_string(),
        filter: label.to_string(),
    }
}

fn popup(items: Vec<lsp::CompletionItem>, row: usize, col: usize) -> CompletionPopup {
    CompletionPopup {
        items,
        sel: 0,
        row,
        col,
    }
}

/// A request in flight: `complete_response` answers it under this id and no other.
fn pend(id: u64, row: usize, prefix: &str) -> PendingCompletion {
    PendingCompletion::new(id, row, prefix)
}

#[test]
fn completion_prefix_word_dot_and_colons() {
    let l: Vec<Vec<char>> = vec![
        "foo.bar".chars().collect(),
        "x::".chars().collect(),
        " a ".chars().collect(),
    ];
    assert_eq!(completion_prefix(&l, 0, 7), Some(("bar".to_string(), 4)));
    assert_eq!(completion_prefix(&l, 0, 4), Some((String::new(), 4)));
    assert_eq!(completion_prefix(&l, 1, 3), Some((String::new(), 3)));
    assert_eq!(completion_prefix(&l, 2, 2), Some(("a".to_string(), 1)));
    assert_eq!(completion_prefix(&l, 2, 3), None);
    assert_eq!(completion_prefix(&l, 2, 0), None);
}

#[test]
fn completion_response_prefix_first_then_fuzzy() {
    // Exact prefix matches come first in the server's order; subsequence matches
    // follow.
    let mut ed = test_ed("x\nis\n");
    ed.bs_mut().cursor = Pos { row: 1, col: 2 };
    ed.completion_q.push_back(pend(1, 1, "is"));
    ed.completion = Some(popup(Vec::new(), 1, 0));
    // sortText carries the server's ranking: exact matches first here.
    let it = |label: &str, sort: &str| {
        let mut c = citem(label, 6);
        c.sort = sort.to_string();
        c
    };
    ed.complete_response(
        1,
        vec![
            it("into_raw_parts", "3"),
            it("is_empty", "1"),
            it("__is_long", "4"),
            it("as_bytes", "5"),
            it("is_ascii", "2"),
        ],
    );
    let p = ed.completion.as_ref().unwrap();
    let labels: Vec<_> = p.items.iter().map(|i| i.label.as_str()).collect();
    // "into_raw_parts" is a subsequence match (i…s), after the exact ones;
    // "as_bytes" has no `i` and is dropped.
    assert_eq!(
        labels,
        vec!["is_empty", "is_ascii", "into_raw_parts", "__is_long"]
    );
    assert_eq!(p.sel, 0);
    assert!(ed.completion_q.is_empty(), "queue entry consumed");
    // Empty prefix (right after `.`): the server's list is kept as-is.
    let mut ed2 = test_ed("x.\n");
    ed2.bs_mut().cursor = Pos { row: 0, col: 2 };
    ed2.completion_q.push_back(pend(2, 0, ""));
    ed2.completion = Some(popup(Vec::new(), 0, 0));
    ed2.complete_response(2, vec![citem("into_raw_parts", 6), citem("zz", 6)]);
    assert_eq!(ed2.completion.as_ref().unwrap().items.len(), 2);
}

#[test]
fn completion_fallback_junk_parks_popup_and_retries() {
    // A `.`-context answered with path fallback (rust-analyzer still scanning) is
    // not applied; the same items in a word context are legitimate.
    let mut ed = test_ed("text.\n");
    ed.bs_mut().cursor = Pos { row: 0, col: 5 };
    ed.completion_q.push_back(pend(3, 0, ""));
    ed.completion = Some(popup(Vec::new(), 0, 5));
    ed.complete_response(3, vec![citem("crate::", 0), citem("text", 6)]);
    assert!(
        ed.completion.as_ref().unwrap().items.is_empty(),
        "fallback junk parked"
    );
    assert!(ed.completion_retry.is_some(), "re-request scheduled");
    assert_eq!(ed.completion_retries, 1);
    // Timer elapsed: the poll consumes it and keeps the popup (no LSP here, so a
    // no-op).
    ed.completion_retry = Some(Instant::now() - Duration::from_millis(1));
    ed.completion_retry_poll();
    assert!(ed.completion.is_some());
    assert!(ed.completion_retry.is_none(), "timer consumed");
    // Word context: path items are legitimate.
    let mut ed2 = test_ed("cra\n");
    ed2.bs_mut().cursor = Pos { row: 0, col: 3 };
    ed2.completion_q.push_back(pend(4, 0, "cra"));
    ed2.completion = Some(popup(Vec::new(), 0, 0));
    ed2.complete_response(4, vec![citem("crate::", 0)]);
    assert_eq!(ed2.completion.as_ref().unwrap().items.len(), 1);
    // A good dot-context response resets the retry state.
    let mut ed3 = test_ed("text.\n");
    ed3.bs_mut().cursor = Pos { row: 0, col: 5 };
    ed3.completion_q.push_back(pend(5, 0, ""));
    ed3.completion = Some(popup(Vec::new(), 0, 5));
    ed3.completion_retries = 3;
    ed3.complete_response(5, vec![citem("is_empty", 1)]);
    assert_eq!(ed3.completion.as_ref().unwrap().items.len(), 1);
    assert!(ed3.completion_retry.is_none());
    assert_eq!(ed3.completion_retries, 0);
}

#[test]
fn completion_response_stale_or_missing_popup() {
    // Response for an older keystroke: dropped, popup untouched.
    let mut ed = test_ed("ab\n");
    ed.bs_mut().cursor = Pos { row: 0, col: 2 };
    ed.completion_q.push_back(pend(6, 0, "a"));
    ed.completion = Some(popup(vec![citem("ab", 6)], 0, 0));
    ed.complete_response(6, vec![citem("abc", 6)]);
    let p = ed.completion.as_ref().unwrap();
    assert_eq!(p.items.len(), 1, "stale response must not replace items");
    // Response for a different row than the cursor: popup closed.
    let mut ed2 = test_ed("ab\n");
    ed2.completion_q.push_back(pend(7, 0, "ab"));
    ed2.completion = Some(popup(Vec::new(), 5, 0));
    ed2.complete_response(7, vec![citem("ab", 6)]);
    assert!(ed2.completion.is_none());
    // Matched context but no popup open at all: ignored, queue cleared.
    let mut ed3 = test_ed("ab\n");
    ed3.bs_mut().cursor = Pos { row: 0, col: 2 };
    ed3.completion_q.push_back(pend(8, 0, "ab"));
    ed3.complete_response(8, vec![citem("ab", 6)]);
    assert!(ed3.completion.is_none());
    assert!(ed3.completion_q.is_empty());
    // No request in flight: response ignored.
    let mut ed4 = test_ed("ab\n");
    ed4.completion = Some(popup(Vec::new(), 0, 0));
    ed4.complete_response(9, vec![citem("ab", 6)]);
    assert!(ed4.completion_q.is_empty());
}

#[test]
fn completion_response_no_matches_closes() {
    let mut ed = test_ed("zz\n");
    ed.bs_mut().cursor = Pos { row: 0, col: 2 };
    ed.completion_q.push_back(pend(10, 0, "zz"));
    ed.completion = Some(popup(Vec::new(), 0, 0));
    ed.complete_response(10, vec![]);
    assert!(ed.completion.is_none());
}

#[test]
fn completion_response_lands_on_the_request_its_id_names() {
    // Two requests in flight and the server answers the second one first: the answer
    // is read against the second request's context, not the first one's.
    let mut ed = test_ed("pri\nis\n");
    ed.bs_mut().cursor = Pos { row: 1, col: 2 };
    ed.completion_q.push_back(pend(1, 0, "pri"));
    ed.completion_q.push_back(pend(2, 1, "is"));
    ed.completion = Some(popup(Vec::new(), 1, 0));
    ed.complete_response(2, vec![citem("is_empty", 6), citem("zz", 6)]);
    let p = ed.completion.as_ref().unwrap();
    assert_eq!(
        p.items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(),
        vec!["is_empty"],
        "the second answer applied to the second request"
    );
    // The unanswered request is still in flight, unshifted and answerable.
    assert_eq!(ed.completion_q.len(), 1, "the first request still pending");
    assert_eq!(ed.completion_q.front().unwrap().id, 1);
}

#[test]
fn completion_response_for_an_unknown_id_changes_nothing() {
    // An answer for a request that was never sent - or was pruned and its id
    // forgotten - is dropped, not applied to whatever entry is at the front.
    let mut ed = test_ed("is\n");
    ed.bs_mut().cursor = Pos { row: 0, col: 2 };
    ed.completion_q.push_back(pend(1, 0, "is"));
    ed.completion = Some(popup(Vec::new(), 0, 0));
    ed.complete_response(99, vec![citem("is_empty", 6)]);
    assert!(
        ed.completion.as_ref().unwrap().items.is_empty(),
        "an answer for a request nobody sent must not land"
    );
    assert_eq!(ed.completion_q.len(), 1, "the pending request survives it");
}

#[test]
fn completion_answer_after_the_deadline_is_dropped() {
    // A request the server has not answered by the deadline is pruned: its late
    // answer finds nothing to land on, and the request behind it is untouched.
    let mut ed = test_ed("is\n");
    ed.bs_mut().cursor = Pos { row: 0, col: 2 };
    let mut stale = pend(1, 0, "is");
    stale.sent = Instant::now() - COMPLETION_DEADLINE;
    ed.completion_q.push_back(stale);
    ed.completion_q.push_back(pend(2, 0, "is"));
    ed.completion = Some(popup(Vec::new(), 0, 0));
    ed.complete_response(1, vec![citem("is_empty", 6)]);
    assert!(
        ed.completion.as_ref().unwrap().items.is_empty(),
        "a late answer to an expired request must not land"
    );
    assert_eq!(
        ed.completion_q.len(),
        1,
        "the expired entry pruned, the live one kept"
    );
    assert_eq!(ed.completion_q.front().unwrap().id, 2);
    // The live request still answers, against the same context.
    ed.complete_response(2, vec![citem("is_ascii", 6)]);
    assert_eq!(ed.completion.as_ref().unwrap().items.len(), 1);
}

#[test]
fn completion_accept_inserts_remainder() {
    let mut ed = test_ed("pri\n");
    ed.bs_mut().cursor = Pos { row: 0, col: 3 };
    ed.completion = Some(popup(vec![citem("println!", 3)], 0, 0));
    ed.completion_accept();
    assert_eq!(lines(&ed), vec!["println!"]);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 8 });
    assert!(ed.completion.is_none());
}

#[test]
fn completion_accept_replaces_divergent_prefix() {
    let mut ed = test_ed("pri\n");
    ed.bs_mut().cursor = Pos { row: 0, col: 3 };
    ed.completion = Some(popup(vec![citem("puts", 6)], 0, 0));
    ed.completion_accept();
    assert_eq!(lines(&ed), vec!["puts"]);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 4 });
}

/// A snippet's `insertText` can carry newlines. They must break rows: a raw `\n`
/// inside a row makes the wrap table, the renderer and search disagree with the
/// buffer, which reads as one long row with an embedded break.
#[test]
fn completion_accept_splits_a_snippet_into_rows() {
    let mut ed = test_ed("x.");
    ed.bs_mut().cursor = Pos { row: 0, col: 2 };
    ed.completion = Some(popup(vec![citem("a\nb", 15)], 0, 0));
    ed.completion_accept();
    assert_eq!(lines(&ed), vec!["x.a", "b"]);
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 1 });
    // The whole multi-row insert is one undo step, like a paste.
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["x."]);
}

#[test]
fn completion_nav_wraps_and_esc_closes() {
    let mut ed = test_ed("pri\n");
    ed.bs_mut().cursor = Pos { row: 0, col: 3 };
    ed.completion = Some(popup(vec![citem("print!", 3), citem("println!", 3)], 0, 0));
    press(&mut ed, KeyCode::Down, Mods::NONE);
    assert_eq!(ed.completion.as_ref().unwrap().sel, 1);
    assert_eq!(ed.bs().cursor.col, 3, "cursor must not move");
    press(&mut ed, KeyCode::Up, Mods::NONE);
    assert_eq!(ed.completion.as_ref().unwrap().sel, 0);
    press(&mut ed, KeyCode::Char('n'), Mods::CTRL);
    assert_eq!(ed.completion.as_ref().unwrap().sel, 1);
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert!(ed.completion.is_none());
}

#[test]
fn completion_enter_accepts_not_newline() {
    let mut ed = test_ed("pri\n");
    ed.bs_mut().cursor = Pos { row: 0, col: 3 };
    ed.completion = Some(popup(vec![citem("print!", 3)], 0, 0));
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(lines(&ed), vec!["print!"]);
    assert_eq!(ed.bs().cursor.col, 6);
}

#[test]
fn completion_typing_backspace_and_space_lifecycle() {
    // No LSP: the popup cannot reopen, but typing inside the word keeps it alive.
    let mut ed = test_ed("pr x\n");
    ed.bs_mut().cursor = Pos { row: 0, col: 2 };
    ed.completion = Some(popup(vec![citem("pr", 6)], 0, 0));
    press_text(&mut ed, "i");
    assert!(ed.completion.is_some(), "identifier char keeps popup");
    press(&mut ed, KeyCode::Backspace, Mods::NONE);
    assert!(ed.completion.is_some(), "backspace inside word keeps popup");
    press(&mut ed, KeyCode::Char(' '), Mods::NONE);
    assert!(ed.completion.is_none(), "space closes popup");
}

// ---------- jump to definition (M-. / M-,) ----------

fn named_ed(text: &str, path: &str) -> Editor {
    let mut ed = test_ed(text);
    ed.bs_mut().buf.name = Some(std::path::PathBuf::from(path));
    ed
}

#[test]
fn jump_definition_without_lsp_flashes() {
    let mut ed = test_ed("fn main() {}\n");
    press(&mut ed, KeyCode::Char('.'), Mods::ALT);
    assert_eq!(ed.status_text(), Some("No LSP server".to_string()));
    press(&mut ed, KeyCode::Char(','), Mods::ALT);
    assert_eq!(ed.status_text(), Some("No jump to return to".to_string()));
}

#[test]
fn goto_location_same_file_pushes_stack_and_moves() {
    let p = "/tmp/rano_jump_same.rs";
    let mut ed = named_ed("fn a() {}\nfn b() {}\n", p);
    ed.bs_mut().cursor = Pos { row: 1, col: 3 };
    let loc = lsp::DefLocation {
        uri: lsp::path_to_uri(std::path::Path::new(p)),
        line: 0,
        character: 3,
    };
    ed.goto_location(loc, Pos { row: 1, col: 3 });
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 3 });
    assert_eq!(ed.def_back.len(), 1);
    assert!(ed.def_back[0].buf.is_none());
    assert_eq!(ed.def_back[0].idx, Some(0), "the origin buffer is recorded");
    // M-, returns to the origin row.
    press(&mut ed, KeyCode::Char(','), Mods::ALT);
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 3 });
    assert!(ed.def_back.is_empty());
}

#[test]
fn goto_location_cross_file_swaps_and_back() {
    let target = std::env::temp_dir().join("rano_jump_target.rs");
    std::fs::write(&target, "fn target_fn() {}\n").unwrap();
    let mut ed = named_ed("fn a() {}\n", "/tmp/rano_jump_src.rs");
    ed.bs_mut().cursor = Pos { row: 0, col: 1 };
    let loc = lsp::DefLocation {
        uri: lsp::path_to_uri(&target),
        line: 0,
        character: 3,
    };
    ed.goto_location(loc, Pos { row: 0, col: 1 });
    assert_eq!(lines(&ed), vec!["fn target_fn() {}"]);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 3 });
    // The origin buffer (with its edits) waits on the stack.
    let back = ed.def_back.pop().unwrap();
    let bs = back.buf.expect("single-buffer swap stores the state");
    assert_eq!(
        bs.buf
            .rows()
            .map(|l| l.iter().collect::<String>())
            .collect::<Vec<_>>(),
        vec!["fn a() {}"]
    );
    assert_eq!(back.pos, Pos { row: 0, col: 1 });
    std::fs::remove_file(&target).ok();
}

#[test]
fn goto_location_multibuffer_keeps_origin_and_back_switches() {
    let target = std::env::temp_dir().join("rano_jump_mb.rs");
    std::fs::write(&target, "fn t() {}\n").unwrap();
    let mut ed = named_ed("fn a() {}\n", "/tmp/rano_jump_mb_src.rs");
    ed.config.multibuffer = true;
    let loc = lsp::DefLocation {
        uri: lsp::path_to_uri(&target),
        line: 0,
        character: 3,
    };
    ed.goto_location(loc, Pos { row: 0, col: 6 });
    assert_eq!(ed.cur, 1, "target opened as a new buffer");
    assert_eq!(lines(&ed), vec!["fn t() {}"]);
    press(&mut ed, KeyCode::Char(','), Mods::ALT);
    assert_eq!(ed.cur, 0);
    assert_eq!(lines(&ed), vec!["fn a() {}"]);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 6 });
    std::fs::remove_file(&target).ok();
}

// ---------- `M-.` answered on a tick, not on the press ----------

/// An editor with a server the test answers by hand, named for the same reason
/// `lsp::TestServer` is: the tuple is wide, and a name beats an `allow`.
type LspFixture = (
    Editor,
    std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    mpsc::Sender<(u64, Option<lsp::DefLocation>)>,
);

/// A buffer whose language server the test answers by hand: no process behind it, the
/// bytes it was asked for land in the second value, and the third is how the test hands
/// back an answer at the moment it chooses rather than on a clock.
fn lsp_ed(text: &str, path: &str) -> LspFixture {
    let (client, asked, answers, _said) =
        lsp::test_client(&lsp::path_to_uri(std::path::Path::new(path)));
    let mut ed = named_ed(text, path);
    ed.bs_mut().lsp = Some(client);
    (ed, asked, answers)
}

/// A definition in the buffer's own file, at `line`/`character`.
fn def_at(path: &str, line: u64, character: u64) -> lsp::DefLocation {
    lsp::DefLocation {
        uri: lsp::path_to_uri(std::path::Path::new(path)),
        line,
        character,
    }
}

/// The press is not the answer. A server that has not replied costs a late jump, not
/// three seconds of a screen that will neither draw nor take a key.
#[test]
fn m_dot_returns_with_the_request_in_flight() {
    let p = "/tmp/rano_goto_ask.rs";
    let (mut ed, asked_for, _answers) = lsp_ed("fn a() {}\nfn b() { a(); }\n", p);
    ed.bs_mut().cursor = Pos { row: 1, col: 11 };
    let t = Instant::now();
    press(&mut ed, KeyCode::Char('.'), Mods::ALT);
    let took = t.elapsed();
    assert!(ed.bs().def_ask.is_some(), "the lookup is still in flight");
    // Widened for a loaded box like any other wait for work to arrive, and capped at the
    // deadline: a budget that grew past the 3 s this refuses could no longer see it.
    let bound = crate::timing::wait_budget(Duration::from_millis(500)).min(DEFINITION_DEADLINE);
    assert!(took < bound, "the press held the editor for {took:?}");
    assert!(
        ed.status_text().is_none(),
        "and said nothing yet: {:?}",
        ed.status_text()
    );
    let wire = String::from_utf8(asked_for.lock().unwrap().clone()).unwrap();
    assert!(wire.contains("textDocument/definition"), "asked: {wire}");
    assert!(wire.contains("\"line\":1"), "at the cursor's row: {wire}");
}

/// The answer lands when it arrives, and the press is on the stack for `M-,`.
#[test]
fn a_definition_answer_jumps_where_the_press_asked() {
    let p = "/tmp/rano_goto_land.rs";
    let (mut ed, _asked_for, answers) = lsp_ed("fn a() {}\nfn b() { a(); }\n", p);
    let asked = Pos { row: 1, col: 11 };
    ed.bs_mut().cursor = asked;
    press(&mut ed, KeyCode::Char('.'), Mods::ALT);
    let id = ed.bs().def_ask.clone().expect("a lookup in flight").id;
    answers.send((id, Some(def_at(p, 0, 3)))).unwrap();
    assert!(ed.tick(Instant::now()), "the jump is a change on screen");
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 3 });
    assert!(ed.bs().def_ask.is_none(), "the lookup is spent");
    assert_eq!(ed.def_back.len(), 1, "M-, has the press to go back to");
    assert_eq!(ed.def_back[0].pos, asked);
}

/// An answer is good for the cursor that asked. The operator who has moved since is not
/// moved back: a jump is not something they can undo by looking away.
#[test]
fn a_late_definition_answer_does_not_move_a_cursor_that_has_moved() {
    let p = "/tmp/rano_goto_moved.rs";
    let (mut ed, _asked_for, answers) = lsp_ed("fn a() {}\nfn b() { a(); }\n", p);
    ed.bs_mut().cursor = Pos { row: 1, col: 11 };
    press(&mut ed, KeyCode::Char('.'), Mods::ALT);
    let id = ed.bs().def_ask.clone().expect("a lookup in flight").id;
    press(&mut ed, KeyCode::Left, Mods::NONE);
    answers.send((id, Some(def_at(p, 0, 3)))).unwrap();
    ed.tick(Instant::now());
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 1, col: 10 },
        "a definition that arrives late does not yank the operator"
    );
    assert!(
        ed.def_back.is_empty(),
        "and it is not recorded as a jump either"
    );
    assert!(
        ed.bs().def_ask.is_none(),
        "the lookup is spent, not left waiting"
    );
}

/// Typing and undoing puts the cursor back exactly where it was, so the position alone
/// cannot say the context is intact: the answer would land on a document the server
/// never saw.
#[test]
fn a_definition_answer_is_refused_when_the_text_changed_under_it() {
    let p = "/tmp/rano_goto_edited.rs";
    let (mut ed, _asked_for, answers) = lsp_ed("fn a() {}\nfn b() { a(); }\n", p);
    let asked = Pos { row: 1, col: 11 };
    ed.bs_mut().cursor = asked;
    press(&mut ed, KeyCode::Char('.'), Mods::ALT);
    let id = ed.bs().def_ask.clone().expect("a lookup in flight").id;
    press(&mut ed, KeyCode::Char('x'), Mods::NONE);
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(
        ed.bs().cursor,
        asked,
        "undo put the cursor back where it was"
    );
    answers.send((id, Some(def_at(p, 0, 3)))).unwrap();
    ed.tick(Instant::now());
    assert_eq!(
        ed.bs().cursor,
        asked,
        "the server answered about the text before the edit"
    );
    assert!(ed.def_back.is_empty());
}

/// A second `M-.` REPLACES the first: the newer press is the question still being asked,
/// and its id is the only one an answer can answer to.
#[test]
fn a_second_m_dot_replaces_the_one_in_flight() {
    let p = "/tmp/rano_goto_twice.rs";
    let (mut ed, _asked_for, answers) = lsp_ed("fn a() {}\nfn b() { a(); }\n", p);
    ed.bs_mut().cursor = Pos { row: 0, col: 3 };
    press(&mut ed, KeyCode::Char('.'), Mods::ALT);
    let first = ed.bs().def_ask.clone().expect("the first ask").id;
    ed.bs_mut().cursor = Pos { row: 1, col: 11 };
    press(&mut ed, KeyCode::Char('.'), Mods::ALT);
    let second = ed.bs().def_ask.clone().expect("the second ask").id;
    assert_ne!(first, second, "two requests went out under two ids");
    // The first server answer arrives after the second press. It answers nothing.
    answers.send((first, Some(def_at(p, 0, 0)))).unwrap();
    ed.tick(Instant::now());
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 1, col: 11 },
        "the superseded answer did not jump"
    );
    assert_eq!(
        ed.bs()
            .def_ask
            .clone()
            .expect("the second is still in flight")
            .id,
        second
    );
    answers.send((second, Some(def_at(p, 0, 3)))).unwrap();
    ed.tick(Instant::now());
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 0, col: 3 },
        "the answer that was asked for lands"
    );
}

/// Every client numbers its own requests from 1, so an id alone says nothing about which
/// buffer it belongs to. The answer goes to the buffer that asked, and the buffer on
/// screen is not it.
#[test]
fn a_definition_answer_lands_in_the_buffer_that_asked() {
    let a = "/tmp/rano_goto_a.rs";
    let b = "/tmp/rano_goto_b.rs";
    let (ca, _sa, answers_a, _said_a) =
        lsp::test_client(&lsp::path_to_uri(std::path::Path::new(a)));
    let (cb, _sb, answers_b, _said_b) =
        lsp::test_client(&lsp::path_to_uri(std::path::Path::new(b)));
    let mut ed = named_buffers(&[a, b]);
    ed.buffers[0].lsp = Some(ca);
    ed.buffers[1].lsp = Some(cb);
    press(&mut ed, KeyCode::Char('.'), Mods::ALT);
    let id = ed.buffers[0].def_ask.clone().expect("asked in buffer 0").id;
    ed.cur = 1;
    // The same number, answered by the buffer now on screen, which never asked.
    answers_b.send((id, Some(def_at(b, 0, 3)))).unwrap();
    ed.tick(Instant::now());
    assert_eq!(ed.cur, 1, "the poll left the operator where they were");
    assert_eq!(
        ed.buffers[1].cursor,
        Pos { row: 0, col: 0 },
        "the buffer on screen was not jumped"
    );
    assert!(ed.def_back.is_empty(), "and nothing was recorded as a jump");
    // The asking buffer's own answer, arriving while it is off screen: a jump nobody can
    // see is not delivered, and it does not sit there waiting to be one.
    answers_a.send((id, Some(def_at(a, 0, 3)))).unwrap();
    ed.tick(Instant::now());
    assert_eq!(
        ed.buffers[0].cursor,
        Pos { row: 0, col: 0 },
        "the background buffer kept its cursor"
    );
    assert!(
        ed.buffers[0].def_ask.is_none(),
        "and its lookup is spent rather than wedged"
    );
}

/// The 3 s is still a deadline, and the words are still the ones the blocking call said:
/// a server that died answers nothing, and its last line is the only thing that says so.
#[test]
fn an_unanswered_definition_still_says_the_servers_last_word() {
    let p = "/tmp/rano_goto_dead.rs";
    let (mut ed, _asked_for, _answers) = lsp_ed("fn a() {}\n", p);
    ed.bs_mut()
        .lsp
        .as_ref()
        .expect("a client")
        .record_stderr("panic: index out of bounds");
    press(&mut ed, KeyCode::Char('.'), Mods::ALT);
    // Backdate the ask rather than sleeping for the deadline it is here to prove.
    ed.bs_mut().def_ask.as_mut().expect("in flight").sent = Instant::now() - DEFINITION_DEADLINE;
    assert!(ed.tick(Instant::now()), "a timeout is a change on screen");
    let st = ed.status_text().unwrap_or_default();
    assert!(st.contains("did not respond in time"), "said: {st}");
    assert!(
        st.contains("panic: index out of bounds"),
        "the server's last line is in it: {st}"
    );
    assert!(ed.bs().def_ask.is_none(), "and nothing is left in flight");
}

/// The server stopped: its own last words are flashed, and a lookup it can never answer is
/// dropped with it rather than left to the deadline that would blame it for being slow.
#[test]
fn a_death_notice_is_flashed_and_the_lookup_with_it() {
    let p = "/tmp/rano_goto_gone.rs";
    let (client, _asked, _answers, said) =
        lsp::test_client(&lsp::path_to_uri(std::path::Path::new(p)));
    let mut ed = named_ed("fn a() {}\n", p);
    ed.bs_mut().lsp = Some(client);
    press(&mut ed, KeyCode::Char('.'), Mods::ALT);
    assert!(ed.bs().def_ask.is_some(), "a lookup in flight");
    let death = "LSP: rust-analyzer stopped (last stderr: panic: no memory)";
    said.send(lsp::LspEvent::ServerGone(death.to_string()))
        .unwrap();
    assert!(ed.tick(Instant::now()), "the notice is a change on screen");
    assert_eq!(
        ed.status_text().as_deref(),
        Some(death),
        "the operator is told what stopped and what it said"
    );
    assert!(
        ed.bs().def_ask.is_none(),
        "and the lookup goes with the server that owed it"
    );
}

/// `M-.` and completion on a dead server: neither panics, neither waits, and neither asks.
#[test]
fn a_dead_server_is_not_asked_again() {
    let p = "/tmp/rano_goto_gone2.rs";
    let (mut ed, asked_for, _answers) = lsp_ed("fn a() {}\n", p);
    let death = "LSP: rust-analyzer stopped with nothing on stderr";
    ed.bs().lsp.as_ref().expect("a client").died_for_test(death);
    press(&mut ed, KeyCode::Char('.'), Mods::ALT);
    assert_eq!(
        ed.status_text().as_deref(),
        Some(death),
        "the death is the answer, not 'No definition found'"
    );
    assert!(ed.bs().def_ask.is_none(), "no lookup is left in flight");
    assert!(
        asked_for.lock().unwrap().is_empty(),
        "and nothing was written to a server that is gone"
    );
    // Completion: no request, and no popup no server can ever fill.
    ed.bs_mut().cursor = Pos { row: 0, col: 3 };
    press(&mut ed, KeyCode::Char('.'), Mods::NONE);
    assert!(ed.completion.is_none(), "no empty popup is opened");
    assert!(ed.completion_q.is_empty(), "and no request is pending");
    assert!(asked_for.lock().unwrap().is_empty(), "still nothing sent");
}

/// Esc takes the lookup back, and the answer that arrives after it is thrown away: the
/// operator has said they do not want the jump.
#[test]
fn esc_cancels_a_definition_lookup_and_the_answer_after_it() {
    let p = "/tmp/rano_goto_esc.rs";
    let (mut ed, _asked_for, answers) = lsp_ed("fn a() {}\nfn b() { a(); }\n", p);
    let asked = Pos { row: 1, col: 11 };
    ed.bs_mut().cursor = asked;
    press(&mut ed, KeyCode::Char('.'), Mods::ALT);
    let id = ed.bs().def_ask.clone().expect("a lookup in flight").id;
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert!(ed.bs().def_ask.is_none(), "Esc took the lookup back");
    assert_eq!(
        ed.status_text().as_deref(),
        Some("Cancelled: definition"),
        "and names what it backed out of"
    );
    answers.send((id, Some(def_at(p, 0, 3)))).unwrap();
    ed.tick(Instant::now());
    assert_eq!(ed.bs().cursor, asked, "the answer after it lands nowhere");
    assert!(ed.def_back.is_empty());
}

/// A server that answers with nothing has still answered: the flash is the one the
/// blocking path gave, and the deadline must not fire afterwards for a request that was
/// replied to.
#[test]
fn a_definition_answer_of_nothing_says_so_and_leaves_nothing_waiting() {
    let p = "/tmp/rano_goto_none.rs";
    let (mut ed, _asked_for, answers) = lsp_ed("fn a() {}\n", p);
    let asked = Pos { row: 0, col: 3 };
    ed.bs_mut().cursor = asked;
    press(&mut ed, KeyCode::Char('.'), Mods::ALT);
    let id = ed.bs().def_ask.clone().expect("a lookup in flight").id;
    answers.send((id, None)).unwrap();
    assert!(ed.tick(Instant::now()), "the flash is a change on screen");
    assert_eq!(ed.status_text().as_deref(), Some("No definition found"));
    assert_eq!(ed.bs().cursor, asked, "no jump");
    assert!(ed.def_back.is_empty());
    assert!(
        ed.bs().def_ask.is_none(),
        "a server that answered has answered, and the deadline owes no flash"
    );
}

fn diag(line: usize, col: usize, end_col: usize, severity: u64) -> lsp::Diagnostic {
    lsp::Diagnostic {
        line,
        col,
        end_col,
        message: "m".to_string(),
        severity,
    }
}

#[test]
fn diag_underline_style() {
    let mut ed = test_ed("fn main() {}\n");
    ed.bs_mut().lsp_diags = vec![diag(0, 0, 2, 1)];
    let s = ed.char_style_with(Pos { row: 0, col: 0 }, &ed.all_diags());
    assert_eq!(s, Style::of(Role::DiagError).underline());
    let s = ed.char_style_with(Pos { row: 0, col: 3 }, &ed.all_diags());
    assert!(!s.roles().any(|r| r == Role::DiagError));
    assert!(!s.attrs.contains(crate::style::Attrs::UNDERLINE));
    ed.bs_mut().lsp_diags = vec![diag(0, 0, 2, 2)];
    assert_eq!(
        ed.char_style_with(Pos { row: 0, col: 1 }, &ed.all_diags())
            .top(),
        Role::DiagWarning
    );
    ed.bs_mut().lsp_diags = vec![diag(0, 0, 2, 3)];
    assert_eq!(
        ed.char_style_with(Pos { row: 0, col: 1 }, &ed.all_diags())
            .top(),
        Role::DiagNote
    );
}

#[test]
fn diag_style_priority() {
    let mut ed = test_ed("fn main() {}\n");
    ed.bs_mut().lsp_diags = vec![diag(0, 0, 5, 1)];
    ed.bs_mut().mark = Some(Pos { row: 0, col: 0 });
    ed.bs_mut().cursor = Pos { row: 0, col: 3 };
    assert_eq!(
        ed.char_style_with(Pos { row: 0, col: 1 }, &ed.all_diags()),
        Style::of(Role::Selection)
    );
    ed.bs_mut().mark = None;
    ed.bs_mut().search.query = "fn".to_string();
    ed.bs_mut().search_matches = Some(vec![(Pos { row: 0, col: 0 }, 2)]);
    ed.bs_mut().search.current = 0;
    assert_eq!(
        ed.char_style_with(Pos { row: 0, col: 1 }, &ed.all_diags()),
        Style::of(Role::Match)
    );
}

// Indentation: Tab follows the buffer's own indent style.

#[test]
fn tab_matches_space_indent() {
    let mut ed = test_ed("    a\n\n");
    ed.bs_mut().cursor = Pos { row: 1, col: 0 };
    press(&mut ed, KeyCode::Tab, Mods::NONE);
    assert_eq!(lines(&ed), vec!["    a", "    "]);
    assert_eq!(ed.bs().cursor.col, 4);
}

#[test]
fn tab_aligns_to_next_unit_mid_line() {
    let mut ed = test_ed("    a\n  x");
    ed.bs_mut().cursor = Pos { row: 1, col: 2 };
    press(&mut ed, KeyCode::Tab, Mods::NONE);
    assert_eq!(lines(&ed), vec!["    a", "    x"]);
}

#[test]
fn tab_uses_tab_char_when_file_does() {
    let mut ed = test_ed("\ta\n\tb\n\n");
    ed.config.indent = config::Indent::Auto;
    ed.bs_mut().cursor = Pos { row: 2, col: 0 };
    press(&mut ed, KeyCode::Tab, Mods::NONE);
    assert_eq!(lines(&ed), vec!["\ta", "\tb", "\t"]);
}

#[test]
fn tab_inserts_the_configured_unit_by_default() {
    let mut ed = test_ed("\ta\n\tb\n\n");
    ed.bs_mut().cursor = Pos { row: 2, col: 0 };
    press(&mut ed, KeyCode::Tab, Mods::NONE);
    assert_eq!(lines(&ed), vec!["\ta", "\tb", "    "]);
    // `indent = tabs` is the other way to ask for one, and it is one character.
    let mut ed = test_ed("");
    ed.config.indent = config::Indent::Tabs;
    press(&mut ed, KeyCode::Tab, Mods::NONE);
    press(&mut ed, KeyCode::Char('x'), Mods::NONE);
    assert_eq!(lines(&ed), vec!["\tx"]);
}

#[test]
fn backspace_deletes_indent_run() {
    let mut ed = test_ed("    a\n    x");
    ed.bs_mut().cursor = Pos { row: 1, col: 4 };
    press(&mut ed, KeyCode::Backspace, Mods::NONE);
    assert_eq!(ed.bs().cursor.col, 0);
    assert_eq!(lines(&ed), vec!["    a", "x"]);
}

#[test]
fn backspace_mid_text_still_one_char() {
    let mut ed = test_ed("    ab");
    ed.bs_mut().cursor = Pos { row: 0, col: 6 };
    press(&mut ed, KeyCode::Backspace, Mods::NONE);
    assert_eq!(lines(&ed), vec!["    a"]);
}

// Syntax errors surface without a language server, and zero-width ranges become
// visible.

#[test]
fn syntax_error_diag_without_lsp() {
    let mut buf = Buffer::new();
    buf.name = Some(std::path::PathBuf::from("t.rs"));
    buf.set_rows(vec!["fn main() {".chars().collect()]);
    let mut ed = Editor::new(buf, config::Config::default());
    ed.edit_invalidate();
    // Diagnostics are debounced: do what the run loop does — highlight, then flush.
    ed.ensure_highlight();
    let after_the_pause = std::time::Instant::now() + std::time::Duration::from_millis(400);
    ed.diag_flush(after_the_pause);
    assert!(
        !ed.bs().syntax_diags.is_empty(),
        "unclosed fn block must yield a tree-sitter diagnostic"
    );
    ed.bs_mut()
        .buf
        .set_rows(vec!["fn main() {}".chars().collect()]);
    ed.edit_invalidate();
    ed.ensure_highlight();
    ed.diag_flush(after_the_pause);
    assert!(ed.bs().syntax_diags.is_empty(), "clean parse has no diags");
}

#[test]
fn zero_width_diag_widened_to_one_column() {
    let lines = vec!["abcdefghij".chars().collect::<Vec<char>>()];
    let mut d = diag(0, 5, 5, 1);
    editor::widen_zero_width(std::slice::from_mut(&mut d), &lines);
    assert_eq!((d.col, d.end_col), (5, 6));
    let mut d = diag(0, 10, 10, 1); // insertion point at EOL
    editor::widen_zero_width(std::slice::from_mut(&mut d), &lines);
    assert_eq!((d.col, d.end_col), (9, 10));
}

#[test]
fn jump_next_diag_includes_syntax_diags() {
    let mut buf = Buffer::new();
    buf.name = Some(std::path::PathBuf::from("t.rs"));
    buf.set_rows(vec!["fn broken(".chars().collect()]);
    let mut ed = Editor::new(buf, config::Config::default());
    ed.edit_invalidate();
    ed.jump_next_diag();
    assert_eq!(ed.bs().cursor.row, 0, "jumps to the tree-sitter error");
}

#[test]
fn jump_next_diag_wraps() {
    let mut ed = test_ed("a\nb\nc\nd\ne");
    ed.bs_mut().lsp_diags = vec![diag(3, 0, 1, 1), diag(1, 0, 1, 2)];
    ed.bs_mut().cursor = Pos { row: 0, col: 0 };
    ed.jump_next_diag();
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 0 });
    ed.jump_next_diag();
    assert_eq!(ed.bs().cursor, Pos { row: 3, col: 0 });
    ed.jump_next_diag();
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 0 }, "wrap past the last");
    assert!(ed.bs().mark.is_none());
}

#[test]
fn jump_next_diag_empty_flashes() {
    let mut ed = test_ed("a\nb");
    ed.bs_mut().cursor = Pos { row: 1, col: 0 };
    press(&mut ed, KeyCode::Char('d'), Mods::ALT);
    let st = ed.status_text().unwrap();
    assert!(st.contains("No diagnostics"), "status: {st}");
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 0 });
}

// Exec is async: output lands below the spawn row as one undo step; a failure
// records none.

fn poll_until(ed: &mut Editor, done: impl Fn(&Editor) -> bool) {
    let deadline = Instant::now() + crate::timing::wait_budget(Duration::from_secs(5));
    while !done(ed) {
        assert!(Instant::now() < deadline, "job did not finish in time");
        std::thread::sleep(Duration::from_millis(10));
        ed.exec_poll();
    }
}

#[test]
fn exec_async_inserts_output_one_undo() {
    let mut ed = test_ed("");
    ed.do_exec("printf hi");
    assert!(ed.bs().exec_job.is_some());
    poll_until(&mut ed, |ed| ed.bs().exec_job.is_none());
    assert_eq!(lines(&ed), vec!["", "hi"]);
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 0 });
    let st = ed.status_text().unwrap();
    assert!(st.contains("Ran: printf hi"), "status: {st}");
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec![""]);
}

#[test]
fn exec_failure_no_undo_step() {
    let mut ed = test_ed("");
    ed.do_exec("false");
    poll_until(&mut ed, |ed| ed.bs().exec_job.is_none());
    let st = ed.status_text().unwrap();
    assert!(st.contains("Exit code"), "status: {st}");
    assert_eq!(lines(&ed), vec![""]);
    assert!(ed.bs().undo.is_empty(), "failure must record no undo step");
    assert!(!ed.bs().buf.modified, "failure must not edit_invalidate");
    assert!(!ed.bs().lsp_dirty, "failure must not edit_invalidate");
}

#[test]
fn status_shows_running_command() {
    let mut ed = test_ed("");
    ed.do_exec("sleep 0.3");
    ed.status = None; // skip the spawn flash; exercise the exec_job arm
    let st = ed.status_text().unwrap();
    assert!(st.contains("Running: sleep 0.3"), "status: {st}");
    poll_until(&mut ed, |ed| ed.bs().exec_job.is_none());
}

/// Until the process is gone AND reaped: `kill(pid, 0)` answers 0 for a zombie, so this is
/// also the proof that `ExecJob::drop` waited rather than orphaned.
fn wait_until_gone(pid: u32) {
    let deadline = Instant::now() + crate::timing::wait_budget(Duration::from_secs(5));
    while unsafe { libc::kill(pid as i32, 0) } == 0 {
        assert!(
            Instant::now() < deadline,
            "pid {pid} is still alive or unreaped"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A second `^T` stops the command it replaces. Overwriting `exec_job` left the first child
/// running, writing into a pipe nobody would ever read again.
#[test]
fn a_second_exec_stops_the_command_it_replaces() {
    let mut ed = test_ed("");
    ed.do_exec("sleep 30");
    let first = ed.bs().exec_job.as_ref().expect("a job").child.id();
    ed.do_exec("sleep 30");
    let second = ed.bs().exec_job.as_ref().expect("the new job").child.id();
    assert_ne!(first, second, "the slot holds the new job");
    wait_until_gone(first);
    let st = ed.status_text().unwrap();
    assert!(st.contains("stopped sleep 30"), "the line says so: {st}");
    ed.abort_running_jobs();
    wait_until_gone(second);
}

/// A job that has already finished is collected when a second `^T` replaces it, so what it
/// printed still lands as the edit it would have been.
#[test]
fn replacing_a_finished_exec_keeps_its_output() {
    let mut ed = test_ed("");
    ed.do_exec("printf kept");
    // No `exec_poll` here: the second `^T` does the collecting itself.
    wait_child_exited(&mut ed);
    ed.do_exec("printf next");
    assert!(
        lines(&ed).iter().any(|l| l == "kept"),
        "the finished command's output landed: {:?}",
        lines(&ed)
    );
    poll_until(&mut ed, |ed| ed.bs().exec_job.is_none());
    assert!(
        lines(&ed).iter().any(|l| l == "next"),
        "and so did the new one's: {:?}",
        lines(&ed)
    );
}

/// The window that drain closes, without a race in it: `sh` is gone but the backgrounded
/// `sleep` inherited its stdout and holds the pipe open, so the poll answers no and the
/// old code dropped what the command had already printed.
#[test]
fn replacing_an_exec_whose_pipe_is_still_held_keeps_its_output() {
    let mut ed = test_ed("");
    ed.do_exec("printf held; sleep 0.5 &");
    wait_child_exited(&mut ed);
    ed.do_exec("printf next");
    assert!(
        lines(&ed).iter().any(|l| l == "held"),
        "the finished command's output landed even with its pipe held open: {:?}",
        lines(&ed)
    );
    poll_until(&mut ed, |ed| ed.bs().exec_job.is_none());
    assert!(
        lines(&ed).iter().any(|l| l == "next"),
        "and so did the new one's: {:?}",
        lines(&ed)
    );
}

/// Quitting stops a command still running: no child outlives the editor.
#[test]
fn quitting_stops_a_running_command() {
    let mut ed = test_ed("");
    ed.do_exec("sleep 30");
    let pid = ed.bs().exec_job.as_ref().expect("a job").child.id();
    ed.abort_running_jobs();
    assert!(ed.bs().exec_job.is_none(), "the slot is empty");
    wait_until_gone(pid);
}

/// The pid a running command has written to a file, once it gets there.
fn poll_pid_file(path: &std::path::Path) -> u32 {
    let deadline = Instant::now() + crate::timing::wait_budget(Duration::from_secs(5));
    loop {
        if let Ok(text) = fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse::<u32>()
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "no pid ever written to {path:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Stopping a job reaches what it started, not just `sh`: the command records its
/// grandchild's pid, and that pid goes with the job that spawned it.
#[test]
fn stopping_a_command_stops_what_it_started() {
    let dir = temp_dir("exec-group");
    let pidfile = dir.0.join("grandchild.pid");
    let mut ed = test_ed("");
    // The temp path has spaces in it, so the redirect needs it quoted.
    ed.do_exec(&format!(
        "sleep 30 & echo $! > '{}'; wait",
        pidfile.display()
    ));
    let grandchild = poll_pid_file(&pidfile);
    assert_eq!(
        unsafe { libc::kill(grandchild as i32, 0) },
        0,
        "the grandchild runs while its job does"
    );
    ed.do_exec("sleep 30"); // replaces the first job, and so drops it
    wait_until_gone(grandchild);
    ed.abort_running_jobs();
}

/// Closing a buffer with a command running stops it too: the job belongs to the buffer, and
/// outliving it would leave a process nobody can report on or insert the output of.
#[test]
fn closing_a_buffer_stops_its_running_command() {
    let mut ed = named_buffers(&["/tmp/rano_exec_close0", "/tmp/rano_exec_close1"]);
    ed.do_exec("sleep 30");
    let pid = ed.bs().exec_job.as_ref().expect("a job").child.id();
    ed.remove_current_buffer();
    assert!(ed.bs().exec_job.is_none(), "the job went with its buffer");
    wait_until_gone(pid);
}

/// A command asked for in one buffer lands in that buffer even after the operator switches
/// away. The poll read only the current buffer, so the output never arrived and the job sat
/// in the slot holding a pipe nobody was reading.
#[test]
fn a_command_lands_in_the_buffer_it_was_asked_for() {
    let mut ed = named_buffers(&["/tmp/rano_exec_bg0", "/tmp/rano_exec_bg1"]);
    ed.do_exec("printf landed");
    ed.cur = 1;
    poll_until(&mut ed, |ed| ed.buffers[0].exec_job.is_none());
    assert!(
        ed.buffers[0].buf.text().contains("landed"),
        "buffer 0 got its output: {:?}",
        ed.buffers[0].buf.text()
    );
    assert!(
        !ed.buffers[1].buf.text().contains("landed"),
        "the buffer on screen was not written into: {:?}",
        ed.buffers[1].buf.text()
    );
    assert_eq!(ed.cur, 1, "the poll left the operator where they were");
}

/// Why `do_exec` polls its own buffer rather than every one: a background buffer's
/// finished job answers `true`, the drain is skipped, and the command this buffer just
/// finished is dropped anyway.
#[test]
fn replacing_a_finished_exec_collects_its_own_buffer_when_another_lands() {
    let mut ed = named_buffers(&["/tmp/rano_exec_own0", "/tmp/rano_exec_own1"]);
    // `sh` is gone but the backgrounded `sleep` holds its stdout, so this buffer's job
    // stays uncollectable for a moment.
    ed.do_exec("printf held; sleep 0.5 &");
    ed.cur = 1;
    ed.do_exec("printf other");
    wait_child_exited(&mut ed);
    ed.cur = 0;
    wait_child_exited(&mut ed);
    ed.do_exec("printf next");
    assert!(
        lines(&ed).iter().any(|l| l == "held"),
        "this buffer's finished command landed: {:?}",
        lines(&ed)
    );
    poll_until(&mut ed, |ed| ed.bs().exec_job.is_none());
    ed.cur = 1;
    assert!(
        lines(&ed).iter().any(|l| l == "other"),
        "and so did the background one's: {:?}",
        lines(&ed)
    );
}

/// Esc stops the command of the buffer you are in, not one you switched away from. A job
/// in a background buffer is stopped by closing that buffer or by its own deadline.
#[test]
fn esc_in_another_buffer_leaves_a_background_job_running() {
    let mut ed = named_buffers(&["/tmp/rano_exec_bg0", "/tmp/rano_exec_bg1"]);
    ed.do_exec("sleep 30");
    let pid = ed.buffers[0].exec_job.as_ref().expect("a job").child.id();
    ed.cur = 1;
    assert!(!ed.stop_running_command(), "nothing to stop here");
    assert!(ed.buffers[0].exec_job.is_some(), "the job keeps running");
    ed.cur = 0;
    assert!(
        ed.stop_running_command(),
        "and it stops from its own buffer"
    );
    wait_until_gone(pid);
}

// `[keys]` in config.toml: what parses, what is refused, and what is said.

/// A `[keys]` line against a SHARED host row is refused — by its parsed keys, so another
/// spelling of the same key is refused too — a bad chord, an empty chord, a chord through a
/// bound command, an unknown command and an unknown map are all refused, each naming its
/// line, none silently dropped, and none of them taking the editor down.
#[test]
fn keys_refusals_name_their_line() {
    let text = concat!(
        "[keys]\n",
        "\"C-]\" = \"cut\"\n",
        "\"S-M-i\" = \"cut\"\n",
        "\"not a chord\" = \"cut\"\n",
        "\"\" = \"cut\"\n",
        "\"C-x k\" = \"cut\"\n",
        "\"M-x\" = \"no-such-command\"\n",
        "\"M-x\" = \"no-such-map\"\n",
        "[keys.nosuchmap]\n",
        "\"M-x\" = \"cut\"\n",
    );
    let mut ed = test_ed("x");
    ed.config.key_bindings = config::parse_config(text).key_bindings;
    ed.apply_key_config();
    assert_eq!(
        ed.config.key_problems,
        vec![
            "config.toml:2: C-] belongs to the host, not to a map".to_string(),
            "config.toml:3: S-M-i belongs to the host, not to a map".to_string(),
            "config.toml:4: \"not a chord\" is not a chord".to_string(),
            "config.toml:5: an empty chord".to_string(),
            "config.toml:6: C-x k goes through C-x, which is a command".to_string(),
            "config.toml:7: no command \"no-such-command\"".to_string(),
            "config.toml:8: no command \"no-such-map\"".to_string(),
            "config.toml:10: no map \"nosuchmap\"".to_string(),
        ]
    );
}

/// Several bad `[keys]` lines: the flash names the first with its line and counts the rest,
/// and the list itself — which is what startup prints to stderr, one line each — carries
/// every refusal, so none is invisible.
#[test]
fn every_keys_refusal_is_said_not_just_the_first() {
    let text = concat!(
        "[keys]\n",
        "\"C-]\" = \"cut\"\n",
        "\"not a chord\" = \"cut\"\n",
        "\"M-x\" = \"no-such-command\"\n",
        "[keys.nosuchmap]\n",
        "\"M-x\" = \"cut\"\n",
    );
    let cfg = config::parse_config(text);
    let mut buf = crate::buffer::Buffer::new();
    buf.set_rows(vec![vec!['x']]);
    let ed = Editor::new(buf, cfg);
    // What stderr prints: every refusal, each with its line.
    assert_eq!(ed.config.key_problems.len(), 4, "none dropped");
    assert!(ed.config.key_problems[0].contains("config.toml:2"));
    assert!(ed.config.key_problems[1].contains("config.toml:3"));
    assert!(ed.config.key_problems[2].contains("config.toml:4"));
    assert!(ed.config.key_problems[3].contains("config.toml:6"));
    // What the flash says: the first, and the count of the rest.
    let said = ed.status.as_ref().expect("a flash").text.clone();
    assert!(said.contains("config.toml:2"), "the first: {said:?}");
    assert!(said.contains("and 3 more on stderr"), "the rest: {said:?}");
}

/// A bad line of `config.toml` was ignored in silence: a setting that does nothing then looks
/// exactly like one that was obeyed. Now the flash names the first with its line and counts the
/// rest, every one is in the list startup prints to stderr, and the lines that did parse stand -
/// a broken file costs the lines it broke, not the editor.
#[test]
fn a_bad_config_line_is_said_and_startup_still_happens() {
    let cfg = config::parse_config(concat!(
        "tab_width = wide\n",
        "wrap = maybe\n",
        "this is not a setting\n",
        "tab_width = 3\n",
    ));
    let mut buf = crate::buffer::Buffer::new();
    buf.set_rows(vec![vec!['x']]);
    let ed = Editor::new(buf, cfg);
    assert_eq!(ed.config.tab_width, 3, "the good line still counted");
    // What stderr carries: every unusable line, each with its line number.
    assert_eq!(ed.config.problems.len(), 3, "{:?}", ed.config.problems);
    assert!(ed.config.problems[0].contains("config.toml:1"));
    assert!(ed.config.problems[1].contains("config.toml:2"));
    assert!(ed.config.problems[2].contains("config.toml:3"));
    // What the flash says: the first, and the count of the rest.
    let said = ed.status.as_ref().expect("a flash").text.clone();
    assert!(
        said.contains("tab_width needs a number"),
        "the first: {said:?}"
    );
    assert!(said.contains("and 2 more on stderr"), "the rest: {said:?}");
}

/// A `[keys]` line with no `=` is refused by its line, not dropped: a silent drop is a
/// binding the operator believes in.
#[test]
fn a_keys_line_with_no_equals_is_refused_by_its_line() {
    let cfg = config::parse_config("[keys]\n\"M-q\" \"cut\"\n");
    assert!(cfg.key_bindings.is_empty(), "nothing bound");
    assert_eq!(
        cfg.key_problems,
        vec!["config.toml:2: not a binding".to_string()]
    );
}

/// A binding lands where it says, and `""` unbinds what was there.
#[test]
fn a_keys_binding_binds_and_emptiness_unbinds() {
    use crate::keymap::{Lookup, lookup, parse_seq};
    let seq = parse_seq("M-K j").unwrap();
    let mut ed = test_ed("x");
    let mut bindings = config::parse_config("[keys]\n\"M-K j\" = \"cut\"\n").key_bindings;
    bindings.extend(config::parse_config("[keys]\n\"M-K j\" = \"\"\n").key_bindings);
    ed.config.key_bindings = bindings;
    ed.apply_key_config();
    assert!(
        ed.config.key_problems.is_empty(),
        "{:?}",
        ed.config.key_problems
    );
    // The binding landed and the later `""` took it off again.
    assert_eq!(lookup(&[&ed.keymaps.global], &seq), Lookup::Unbound);
    // Without the unbinding, the command is there.
    let mut ed = test_ed("x");
    ed.config.key_bindings = config::parse_config("[keys]\n\"M-K j\" = \"cut\"\n").key_bindings;
    ed.apply_key_config();
    assert_eq!(lookup(&[&ed.keymaps.global], &seq), Lookup::Command("cut"));
}

// Bracketed paste: one undo step, \r stripped, cursor at the end.

/// A paste with a prompt open fills the prompt, not the buffer: first line only, at its cursor.
#[test]
fn paste_text_with_a_prompt_open_fills_the_prompt() {
    let mut ed = test_ed("abc");
    ed.prompt = Some(crate::prompt::Prompt {
        kind: PromptKind::Search,
        text: "xy".to_string(),
        cursor: 1,
    });
    ed.paste_text("one\ntwo");
    assert_eq!(lines(&ed), vec!["abc"], "the buffer is unmodified");
    let p = ed.prompt.as_ref().expect("the prompt is still open");
    assert_eq!(p.text, "xoney", "first line only, at the prompt's cursor");
    assert_eq!(p.cursor, 4);
}

/// M-| opens the filter prompt, the command is pasted into it, and Enter filters: the mark is
/// still there, because the paste never touched the buffer.
#[test]
fn paste_into_the_filter_prompt_then_enter_does_not_panic() {
    let mut ed = test_ed("b\na");
    ed.bs_mut().mark = Some(Pos { row: 0, col: 0 });
    ed.bs_mut().cursor = Pos { row: 1, col: 1 };
    press(&mut ed, KeyCode::Char('|'), Mods::ALT);
    assert!(matches!(
        ed.prompt.as_ref().map(|p| p.kind),
        Some(PromptKind::FilterCmd)
    ));
    ed.paste_text("sort");
    assert_eq!(
        ed.prompt.as_ref().expect("still prompting").text,
        "sort",
        "the paste went to the prompt"
    );
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert!(ed.prompt.is_none(), "the prompt ran");
    // Enter starts the job; the poll is what lands it.
    poll_until(&mut ed, |ed| ed.bs().exec_job.is_none());
    assert_eq!(lines(&ed), vec!["a", "b"], "the filter sorted the rows");
}

/// A filter with no mark is a flash, not a panic: an edit between M-| and Enter can clear the
/// selection, and then the filter has no input.
#[test]
fn a_filter_without_a_mark_flashes_instead_of_panicking() {
    let mut ed = test_ed("b\na");
    ed.bs_mut().mark = None;
    ed.do_filter("sort");
    assert_eq!(lines(&ed), vec!["b", "a"], "nothing was filtered");
}

/// `^Z` is the host's suspend, not a character and no longer undo: the editor types nothing,
/// undoes nothing, and asks once.
#[test]
fn ctrl_z_asks_for_a_suspend_and_edits_nothing() {
    let mut ed = test_ed("one\ntwo");
    press_text(&mut ed, "ab");
    assert!(!ed.take_suspend(), "nothing is asked before the key");
    press(&mut ed, KeyCode::Char('z'), Mods::CTRL);
    assert!(ed.take_suspend(), "^Z is the host's suspend");
    assert!(
        !ed.take_suspend(),
        "asked once per press, not once per read"
    );
    assert_eq!(
        lines(&ed),
        vec!["abone", "two"],
        "^Z typed or undid something"
    );
}

/// M-| is a job: the command returns with the child still running, and the poll splices
/// the output over the region as one undo step.
#[test]
fn a_filter_lands_when_its_command_finishes() {
    let mut ed = test_ed("b\na");
    ed.bs_mut().mark = Some(Pos { row: 0, col: 0 });
    ed.bs_mut().cursor = Pos { row: 1, col: 1 };
    ed.do_filter("sort");
    assert!(
        ed.bs().exec_job.is_some(),
        "the call started the job rather than waiting for it"
    );
    poll_until(&mut ed, |ed| ed.bs().exec_job.is_none());
    assert_eq!(lines(&ed), vec!["a", "b"]);
    assert!(ed.bs().mark.is_none(), "the region is spent");
    let st = ed.status_text().unwrap();
    assert!(st.contains("Filtered 2 lines"), "status: {st}");
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["b", "a"], "one undo step puts it back");
}

/// The reason for the poll path: while the command runs the editor still edits. A
/// keystroke during a slow filter must reach the buffer, not queue behind the child.
#[test]
fn the_editor_still_edits_while_a_filter_runs() {
    let mut ed = test_ed("b\na");
    ed.bs_mut().mark = Some(Pos { row: 0, col: 0 });
    ed.bs_mut().cursor = Pos { row: 0, col: 0 };
    ed.do_filter("sleep 5");
    press(&mut ed, KeyCode::Char('Z'), Mods::NONE);
    assert_eq!(lines(&ed)[0], "Zb", "the keystroke landed while it ran");
    let st = ed.status_text().unwrap();
    assert!(st.contains("Filtering: sleep 5"), "status: {st}");
    let pid = ed.bs().exec_job.as_ref().expect("a job").child.id();
    assert!(ed.stop_running_command(), "and it stops on request");
    wait_until_gone(pid);
}

/// Esc stops a running command instead of clearing the mark: the process group is
/// killed, the output is thrown away, and the mark survives the key.
#[test]
fn esc_stops_a_running_filter() {
    let mut ed = test_ed("b\na");
    ed.bs_mut().mark = Some(Pos { row: 0, col: 0 });
    ed.bs_mut().cursor = Pos { row: 1, col: 1 };
    ed.do_filter("sleep 5");
    let pid = ed.bs().exec_job.as_ref().expect("a job").child.id();
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert!(ed.bs().exec_job.is_none(), "the job is gone");
    assert_eq!(lines(&ed), vec!["b", "a"], "nothing was written");
    assert!(
        ed.bs().mark.is_some(),
        "Esc stopped the command, not the mark"
    );
    let st = ed.status_text().unwrap();
    assert!(st.contains("Stopped: sleep 5"), "status: {st}");
    wait_until_gone(pid);
}

/// The same key stops `^T`, which has no deadline of its own: stopping it by hand is
/// what makes waiting for it safe.
#[test]
fn esc_stops_a_running_exec_command() {
    let mut ed = test_ed("");
    ed.do_exec("sleep 5");
    let pid = ed.bs().exec_job.as_ref().expect("a job").child.id();
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert!(ed.bs().exec_job.is_none(), "the job is gone");
    assert_eq!(lines(&ed), vec![""]);
    let st = ed.status_text().unwrap();
    assert!(st.contains("Stopped: sleep 5"), "status: {st}");
    wait_until_gone(pid);
}

/// A child can exit before the next poll. Esc then throws its output away rather than
/// stopping anything, and says so: nothing was running to stop.
#[test]
fn esc_on_an_exited_job_discards_rather_than_stops() {
    let mut ed = test_ed("b\na");
    ed.bs_mut().mark = Some(Pos { row: 0, col: 0 });
    ed.bs_mut().cursor = Pos { row: 1, col: 1 };
    ed.do_filter("printf Z");
    // Let the child finish; nothing polls it, so the job sits there holding the output.
    // Polled, not slept: a fixed budget is what goes red under a parallel `cargo test`
    // and passes alone.
    wait_child_exited(&mut ed);
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert!(ed.bs().exec_job.is_none(), "the job is gone");
    assert_eq!(lines(&ed), vec!["b", "a"], "the output is thrown away");
    let st = ed.status_text().unwrap();
    assert!(st.contains("Discarded: printf Z"), "status: {st}");
}

/// A replaced `^T` job is never described as stopped once its child has exited. The
/// window is real, not a race: a grandchild that inherited the pipe keeps it open, so
/// `try_finish` holds the job for `READER_GRACE` after the child is gone.
///
/// A second `^T` in that window collects it rather than dropping it, so the line names
/// neither word: the old command ran, printed nothing, and its output landed as an edit.
///
/// The `sleep 30` outlives the test for its remaining seconds. The first `try_wait` to
/// get there reaps and caches the status, here `wait_child_exited`, in the editor the
/// idle poll, so `ExecJob::drop` returns before `kill_group`. That is decided: a detached
/// grandchild is meant to outlive the command. See the comment in `ExecJob::drop`.
#[test]
fn replacing_an_exited_exec_never_says_stopped() {
    let mut ed = test_ed("");
    // `sh` exits at once; the backgrounded `sleep` keeps stdout open, so the job stays
    // in the slot with a child that is already gone.
    ed.do_exec("sleep 30 &");
    wait_child_exited(&mut ed);
    ed.do_exec("printf next");
    let st = ed.status_text().unwrap();
    assert!(
        !st.contains("sleep 30 &"),
        "the finished job was collected, so the line names only the new command: {st}"
    );
    assert!(st.contains("printf next"), "the new command runs: {st}");
}

/// Spin until the job in the slot has a child that is gone. Polling `try_wait` rather
/// than sleeping a fixed time, so a loaded machine costs time and not a red test.
fn wait_child_exited(ed: &mut Editor) {
    let deadline = Instant::now() + crate::timing::wait_budget(Duration::from_secs(5));
    loop {
        let running = ed
            .bs_mut()
            .exec_job
            .as_mut()
            .map(|j| j.child.try_wait().ok().flatten().is_none())
            .unwrap_or(false);
        if !running {
            return;
        }
        assert!(Instant::now() < deadline, "the job never finished");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The poll path leaves the UI live, so the region can be typed into, undone or deleted
/// while the command runs. Writing the output over that would be data loss.
#[test]
fn a_filter_whose_region_moved_while_it_ran_writes_nothing() {
    let mut ed = test_ed("b\na");
    ed.bs_mut().mark = Some(Pos { row: 0, col: 0 });
    ed.bs_mut().cursor = Pos { row: 1, col: 1 };
    ed.do_filter("sleep 0.2; echo Z");
    // Typing with the mark still set replaces the region: the rows the command was
    // given are gone by the time its output arrives.
    press(&mut ed, KeyCode::Char('!'), Mods::NONE);
    poll_until(&mut ed, |ed| ed.bs().exec_job.is_none());
    assert_eq!(lines(&ed), vec!["!"], "the typing wins, not the output");
    let st = ed.status_text().unwrap();
    assert!(st.contains("Buffer changed"), "and it says why: {st}");
}

/// An edit that leaves the row count alone is the one the range cannot catch: only the
/// edit counter says these are not the rows the command was given.
#[test]
fn a_filter_does_not_overwrite_text_typed_into_its_region() {
    let mut ed = test_ed("b\na");
    ed.bs_mut().mark = Some(Pos { row: 0, col: 0 });
    ed.bs_mut().cursor = Pos { row: 1, col: 1 };
    ed.do_filter("sleep 0.2; echo Z");
    ed.bs_mut().mark = None;
    press(&mut ed, KeyCode::Char('!'), Mods::NONE);
    poll_until(&mut ed, |ed| ed.bs().exec_job.is_none());
    assert_eq!(
        lines(&ed),
        vec!["b", "a!"],
        "the typing wins, not the output"
    );
    let st = ed.status_text().unwrap();
    assert!(st.contains("Buffer changed"), "and it says why: {st}");
}

/// A filter that fails is a flash and no edit: no undo step, nothing spliced.
#[test]
fn a_failing_filter_touches_nothing() {
    let mut ed = test_ed("b\na");
    ed.bs_mut().mark = Some(Pos { row: 0, col: 0 });
    ed.bs_mut().cursor = Pos { row: 1, col: 1 };
    ed.do_filter("echo nope >&2; false");
    poll_until(&mut ed, |ed| ed.bs().exec_job.is_none());
    assert_eq!(lines(&ed), vec!["b", "a"]);
    assert!(ed.bs().undo.is_empty(), "a failure records no undo step");
    let st = ed.status_text().unwrap();
    assert!(st.contains("Exit code 1: nope"), "status: {st}");
}

/// One job per slot. A filter asked for while a command runs is refused rather than
/// silently stopping a command nobody asked to stop.
#[test]
fn a_filter_while_a_command_runs_is_refused() {
    let mut ed = test_ed("b\na");
    ed.bs_mut().mark = Some(Pos { row: 0, col: 0 });
    ed.bs_mut().cursor = Pos { row: 1, col: 1 };
    ed.do_exec("sleep 5");
    let running = ed.bs().exec_job.as_ref().expect("a job").child.id();
    ed.do_filter("sort");
    assert_eq!(
        ed.bs().exec_job.as_ref().expect("the same job").child.id(),
        running,
        "the running command kept its slot"
    );
    let st = ed.status_text().unwrap();
    assert!(
        st.contains("Already running") && st.contains("Esc stops it"),
        "status: {st}"
    );
    assert_eq!(lines(&ed), vec!["b", "a"]);
    ed.abort_running_jobs();
    wait_until_gone(running);
}

/// The bound is the filter's own, and it kills: a command that never answers is stopped
/// and the region is left alone. The deadline is injected rather than waited out.
#[test]
fn a_filter_past_its_deadline_is_killed_and_says_so() {
    let mut ed = test_ed("b\na");
    let mut job =
        crate::exec::spawn_filter("sleep 30", "b\na\n".into(), 0, 2, Duration::from_millis(50))
            .expect("spawn sleep");
    job.spawn_gen = ed.bs().edit_gen;
    let pid = job.child.id();
    ed.bs_mut().exec_job = Some(job);
    poll_until(&mut ed, |ed| ed.bs().exec_job.is_none());
    assert_eq!(lines(&ed), vec!["b", "a"], "a killed filter writes nothing");
    let st = ed.status_text().unwrap();
    assert!(st.contains("timed out"), "status: {st}");
    wait_until_gone(pid);
}

/// The mouse is routed by the strip's rectangle: the wheel over the text scrolls the document,
/// the wheel over the strip scrolls the terminal, and a click and a drag in the text still work.
#[test]
fn the_mouse_is_routed_by_the_strips_rectangle() {
    let text = (1..=200)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let mut ed = test_ed(&text);
    ed.bottom.open = true;
    ed.bottom.height = 12;
    ed.bottom
        .new_tab(PathBuf::from("/tmp").as_path(), 40, 6, 200)
        .expect("a shell");
    ed.bottom.tabs[0].send(b"seq 1 60\n");
    let mut ready = false;
    for _ in 0..100 {
        ed.bottom.tabs[0].feed();
        // Exactly the line "60": the echoed command `seq 1 60` also *contains* 60, and a
        // contains-check lets a slow shell fall through before it has printed anything.
        if ed.bottom.tabs[0]
            .lines()
            .iter()
            .any(|l| l.plain().trim() == "60")
        {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(ready, "the shell answered seq");

    // A click places the caret, and a drag selects, exactly as without a terminal.
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 3, 1)));
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 2, col: 0 },
        "the click placed it"
    );
    assert!(ed.handle_mouse(me(MouseKind::Drag(MouseButton::Left), 5, 4)));
    assert!(ed.sel_span().is_some(), "the drag selected");

    // The wheel over the TEXT is the document's, not the terminal's.
    let doc = ed.bs().scroll;
    assert!(ed.handle_mouse(me(MouseKind::WheelDown, 5, 5)));
    assert!(ed.bs().scroll > doc, "the document scrolled");
    assert_eq!(ed.bottom.tabs[0].scroll_pos(), 0, "the terminal did not");

    // The wheel over the STRIP is the terminal's, not the document's.
    let doc = ed.bs().scroll;
    assert!(ed.bottom_mouse(me(MouseKind::WheelUp, 29, 5), 18, 12));
    assert!(
        ed.bottom.tabs[0].scroll_pos() > 0,
        "the terminal scrolled back"
    );
    assert_eq!(ed.bs().scroll, doc, "the document did not scroll");
}

#[test]
fn paste_text_single_and_multiline() {
    let mut ed = test_ed("");
    ed.paste_text("ab\ncd");
    assert_eq!(lines(&ed), vec!["ab", "cd"]);
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 2 });
    let mut ed = test_ed("x");
    ed.paste_text("q");
    assert_eq!(lines(&ed), vec!["qx"]);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 1 });
}

#[test]
fn paste_text_one_undo() {
    let mut ed = test_ed("");
    ed.paste_text("ab\ncd");
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec![""]);
}

#[test]
fn paste_text_strips_cr() {
    let mut ed = test_ed("");
    ed.paste_text("x\r\ny");
    assert_eq!(lines(&ed), vec!["x", "y"]);
}

/// Nothing to insert is not an edit. `paste_text` has this guard; the insert that
/// replaced it did not, so an empty insert opened an undo step that undoes nothing.
#[test]
fn an_empty_insert_records_no_undo_step() {
    let mut ed = test_ed("abc");
    ed.insert_str_plain("");
    assert!(ed.bs().undo.is_empty(), "an empty insert recorded a step");
    assert_eq!(lines(&ed), vec!["abc"]);
}

// M-| filters the selected rows through an external command.

#[test]
fn filter_region_uppercases() {
    let mut ed = test_ed("hello\nworld");
    ed.bs_mut().cursor = Pos { row: 0, col: 5 };
    ed.bs_mut().mark = Some(Pos { row: 0, col: 0 });
    press(&mut ed, KeyCode::Char('|'), Mods::ALT);
    assert!(ed.prompt.is_some());
    press_text(&mut ed, "tr a-z A-Z");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    poll_until(&mut ed, |ed| ed.bs().exec_job.is_none());
    assert_eq!(lines(&ed), vec!["HELLO", "world"]);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 0 });
    assert!(ed.bs().mark.is_none());
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["hello", "world"]);
}

#[test]
fn filter_no_selection_flashes() {
    let mut ed = test_ed("hello");
    press(&mut ed, KeyCode::Char('|'), Mods::ALT);
    let st = ed.status_text().unwrap();
    assert!(st.contains("No selection"), "status: {st}");
    assert!(ed.prompt.is_none());
}

#[test]
fn filter_failure_no_undo() {
    let mut ed = test_ed("hello\nworld");
    ed.bs_mut().cursor = Pos { row: 0, col: 5 };
    ed.bs_mut().mark = Some(Pos { row: 0, col: 0 });
    press(&mut ed, KeyCode::Char('|'), Mods::ALT);
    press_text(&mut ed, "false");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    poll_until(&mut ed, |ed| ed.bs().exec_job.is_none());
    let st = ed.status_text().unwrap();
    assert!(st.contains("Exit code"), "status: {st}");
    assert_eq!(lines(&ed), vec!["hello", "world"]);
    assert_eq!(ed.bs().mark, Some(Pos { row: 0, col: 0 }), "mark unchanged");
    assert!(ed.bs().undo.is_empty(), "failure must record no undo step");
}

#[test]
fn alt_d_jumps_diag_alt_arrows_words() {
    let mut ed = test_ed("ab cd ef");
    ed.bs_mut().lsp_diags = vec![diag(0, 3, 5, 1)];
    press(&mut ed, KeyCode::Char('d'), Mods::ALT);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 3 });
    let mut ed = test_ed("ab cd");
    press(&mut ed, KeyCode::Right, Mods::ALT);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 2 });
    press(&mut ed, KeyCode::Left, Mods::ALT);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 0 });
}

// Horizontal scroll follows the cursor in display cols.

#[test]
fn scroll_x_follows_cursor() {
    let mut ed = test_ed(&"a".repeat(40));
    ed.wrap = false; // horizontal scrolling needs wrap off
    ed.show_line_numbers = false;
    ed.text_w = 10;
    press(&mut ed, KeyCode::End, Mods::NONE);
    ed.adjust_scroll_x();
    assert_eq!(ed.bs().scroll_x, 31);
    press(&mut ed, KeyCode::Home, Mods::NONE);
    ed.adjust_scroll_x();
    assert_eq!(ed.bs().scroll_x, 0);
}

#[test]
fn scroll_x_with_tabs() {
    let mut ed = test_ed("a\tb");
    ed.tab_width = 8;
    ed.wrap = false; // horizontal scrolling needs wrap off
    ed.show_line_numbers = false;
    ed.text_w = 4;
    press(&mut ed, KeyCode::End, Mods::NONE);
    ed.adjust_scroll_x();
    assert_eq!(ed.bs().scroll_x, 6);
}

// M-N toggles the line-number gutter.

#[test]
fn m_n_toggles_line_numbers() {
    let mut ed = test_ed("hi");
    assert!(ed.show_line_numbers, "line numbers default to on");
    press(&mut ed, KeyCode::Char('n'), Mods::ALT);
    assert!(!ed.show_line_numbers);
    press(&mut ed, KeyCode::Char('n'), Mods::ALT);
    assert!(ed.show_line_numbers);
}

// M-\ — soft line wrap: scroll, motion and mouse work in visual rows.

#[test]
fn m_backslash_toggles_wrap() {
    let mut ed = test_ed("hi");
    assert!(ed.wrap, "soft wrap defaults to on (nano)");
    press(&mut ed, KeyCode::Char('\\'), Mods::ALT);
    assert!(!ed.wrap);
    press(&mut ed, KeyCode::Char('\\'), Mods::ALT);
    assert!(ed.wrap);
}

#[test]
fn wrap_table_and_motion_handle_wide_characters() {
    // 5 CJK characters = 10 display columns in a 4-column view: three visual rows
    // of 2, 2 and 1. Nothing may split a glyph.
    let mut ed = test_ed("中文字语言\nx");
    ed.show_line_numbers = false;
    ed.text_w = 4;
    ed.ensure_wrap_prefix();
    assert_eq!(
        ed.bs().wrap_prefix.snapshot(),
        vec![0, 3, 4],
        "10 columns / 4 per row = 3 visual rows"
    );
    assert_eq!(ed.seg_count(0), 3);
    assert_eq!(ed.seg_chars(0, 0), (0, 2));
    assert_eq!(ed.seg_chars(0, 1), (2, 4));
    assert_eq!(ed.seg_chars(0, 2), (4, 5));
    assert_eq!(ed.seg_disp(0, 0), (0, 4));
    assert_eq!(ed.seg_disp(0, 1), (4, 8));
    assert_eq!(ed.seg_disp(0, 2), (8, 10));
    assert_eq!(ed.visual_pos(Pos { row: 0, col: 0 }), 0);
    assert_eq!(ed.visual_pos(Pos { row: 0, col: 1 }), 0);
    assert_eq!(ed.visual_pos(Pos { row: 0, col: 2 }), 1);
    assert_eq!(ed.visual_pos(Pos { row: 0, col: 4 }), 2);
    assert_eq!(ed.disp_in_seg(0, 0), 0);
    assert_eq!(ed.disp_in_seg(0, 1), 2, "one glyph in, on row 0");
    assert_eq!(ed.disp_in_seg(0, 4), 0, "start of the third row");
    // End goes to the end of the visual row, never mid-glyph; Down carries the
    // offset across.
    ed.bs_mut().cursor = Pos { row: 0, col: 0 };
    press(&mut ed, KeyCode::End, Mods::NONE);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 2 });
    press(&mut ed, KeyCode::Home, Mods::NONE);
    ed.bs_mut().cursor = Pos { row: 0, col: 1 };
    press(&mut ed, KeyCode::Down, Mods::NONE);
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 0, col: 3 },
        "one glyph in on the row below"
    );
}

#[test]
fn mouse_pos_maps_wide_columns_to_the_clicked_character() {
    let mut ed = test_ed("中文字语言\nx");
    ed.show_line_numbers = false;
    ed.text_w = 4;
    ed.ensure_wrap_prefix();
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 1, 1)));
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 0 });
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 1, 3)));
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 1 });
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 2, 3)));
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 3 });
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 3, 4)));
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 5 });
}

#[test]
fn wheel_scrolls_wide_rows_by_visual_row() {
    let mut ed = test_ed("中文字语言\nx");
    ed.show_line_numbers = false;
    ed.text_w = 4;
    ed.text_h = 1; // otherwise the sheet fits and there is nowhere to scroll
    ed.ensure_wrap_prefix();
    assert!(ed.handle_mouse(me(MouseKind::WheelDown, 0, 0)));
    assert_eq!(ed.bs().scroll, 3, "one buffer row is three visual rows");
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 0 });
}

#[test]
fn wrap_prefix_counts_visual_rows() {
    let mut ed = test_ed(&format!(
        "{}\n{}\n{}",
        "a".repeat(25),
        "b".repeat(5),
        "c".repeat(15)
    ));
    ed.show_line_numbers = false;
    ed.text_w = 10;
    ed.ensure_wrap_prefix();
    assert_eq!(ed.bs().wrap_prefix.snapshot(), vec![0, 3, 4, 6]);
    assert_eq!(ed.visual_pos(Pos { row: 0, col: 0 }), 0);
    assert_eq!(ed.visual_pos(Pos { row: 0, col: 9 }), 0);
    assert_eq!(ed.visual_pos(Pos { row: 0, col: 10 }), 1);
    assert_eq!(ed.visual_pos(Pos { row: 2, col: 14 }), 5);
    assert_eq!(ed.buf_row_of_visual(2), (0, 2));
    assert_eq!(ed.buf_row_of_visual(3), (1, 0));
    assert_eq!(ed.buf_row_of_visual(5), (2, 1));
    assert_eq!(
        ed.buf_row_of_visual(99),
        (2, 1),
        "clamped to the last visual row"
    );
}

#[test]
fn wrap_prefix_rebuilds_on_edit() {
    let mut ed = test_ed("aaaa");
    ed.show_line_numbers = false;
    ed.text_w = 5;
    ed.ensure_wrap_prefix();
    assert_eq!(ed.bs().wrap_prefix.snapshot(), vec![0, 1]);
    ed.bs_mut().cursor = Pos { row: 0, col: 4 };
    ed.insert_char('b'); // "aaaab" — 5 cols, still one visual row
    ed.insert_char('c'); // "aaaabc" — 6 cols, two visual rows
    ed.ensure_wrap_prefix();
    assert_eq!(ed.bs().wrap_prefix.snapshot(), vec![0, 2]);
}

// ---------- the command line ----------

// ---------- opening at a position ----------

fn ed_with_lines(n: usize) -> Editor {
    let text: String = (1..=n).map(|i| format!("line {i}\n")).collect();
    test_ed(&text)
}

// ---- the host API: open_at, file:line:col, +line, M-S ----

#[test]
fn a_deferred_file_goes_to_its_own_position_when_first_shown() {
    let d = temp_dir("deferred_pos");
    let f = d.0.join("b.txt");
    fs::write(&f, (1..=50).map(|i| format!("l{i}\n")).collect::<String>()).unwrap();
    let mut ed = test_ed("first");
    ed.text_h = 10;
    ed.add_deferred_buffers_at(&[(f.clone(), Some(Pos { row: 29, col: 1 }))]);
    assert_eq!(ed.buffers[1].goto, Some(Pos { row: 29, col: 1 }));
    ed.set_current(1);
    ed.load_now();
    ed.apply_startup_pos();
    assert_eq!(ed.bs().cursor, Pos { row: 29, col: 1 });
    assert!(ed.bs().scroll > 0, "centred, not at the top");
}

#[test]
fn open_at_opens_switches_and_never_discards_unsaved_edits() {
    let d = temp_dir("open_at");
    let a = d.0.join("a.txt");
    let b = d.0.join("b.txt");
    fs::write(&a, "a1\na2\na3\n").unwrap();
    fs::write(&b, "b1\nb2\nb3\nb4\n").unwrap();
    let mut ed = Editor::new(Buffer::from_file(&a).unwrap(), config::Config::default());
    ed.text_h = 10;
    press_text(&mut ed, "X");
    ed.open_at(&b, 3, Some(2)).expect("open");
    assert_eq!(ed.buffers.len(), 2, "the edited buffer was kept");
    assert_eq!(ed.bs().buf.name.as_deref(), Some(b.as_path()));
    assert_eq!(ed.bs().cursor, Pos { row: 2, col: 1 });
    assert!(!ed.config.multibuffer, "the config is as it was");
    ed.open_at(&a, 2, None).expect("switch");
    assert_eq!(ed.bs().buf.name.as_deref(), Some(a.as_path()));
    assert_eq!(lines(&ed)[0], "Xa1", "the edit is still there");
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 0 });
    assert!(ed.open_at(&d.0.join("missing.txt"), 1, None).is_err());
    assert_eq!(ed.buffers.len(), 2);
}

#[test]
fn f8_takes_a_line_after_the_name() {
    let d = temp_dir("f8_line");
    let f = d.0.join("f.txt");
    fs::write(&f, "1\n2\n3\n4\n").unwrap();
    let mut ed = test_ed("");
    ed.text_h = 10;
    ed.prompt = Some(crate::prompt::Prompt {
        kind: PromptKind::OpenName,
        text: format!("{}:3", f.display()),
        cursor: 0,
    });
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert!(ed.prompt.is_none(), "{:?}", ed.status_text());
    assert_eq!(ed.bs().buf.name.as_deref(), Some(f.as_path()));
    assert_eq!(ed.bs().cursor.row, 2);
}

/// The tab title is the thing on screen, so a tab in a stack of terminals says where you are.
#[test]
fn the_tab_title_names_what_is_on_screen() {
    let d = temp_dir("title");
    let a = d.0.join("alpha.txt");
    let b = d.0.join("beta.txt");
    fs::write(&a, "one\n").unwrap();
    fs::write(&b, "two\n").unwrap();

    let mut ed = test_ed("nothing named yet");
    assert_eq!(ed.tab_title(), "untitled · rano");

    ed.config.multibuffer = true;
    assert!(ed.open_file(&a.display().to_string()));
    assert_eq!(ed.tab_title(), "alpha.txt · rano");
    assert!(ed.open_file(&b.display().to_string()));
    assert_eq!(ed.tab_title(), "beta.txt · rano");

    // A switch follows, by the key that switches: the tab is about what is on screen, not about
    // what was opened last.
    press(&mut ed, KeyCode::Char('<'), Mods::ALT);
    assert_eq!(ed.tab_title(), "alpha.txt · rano");
    press(&mut ed, KeyCode::Char('>'), Mods::ALT);
    assert_eq!(ed.tab_title(), "beta.txt · rano");
}

/// `rano .` opened a folder like any other, so its tab says the folder's name and not the dot
/// the shell passed - which is what left the terminal reading `rano .`.
#[test]
fn a_folder_titles_itself_and_not_the_spelling_that_opened_it() {
    let d = temp_dir("title_dir");
    fs::write(d.0.join("one.txt"), "x").unwrap();
    let mut ed = test_ed("");
    assert!(ed.open_file(&d.0.display().to_string()));
    let name = d.0.file_name().unwrap().to_string_lossy().to_string();
    assert_eq!(ed.tab_title(), format!("{name} · rano"));

    let cwd = std::env::current_dir().unwrap();
    let mut ed = test_ed("");
    assert!(ed.open_dir(std::path::Path::new(".")));
    assert_eq!(
        ed.tab_title(),
        format!("{} · rano", cwd.file_name().unwrap().to_string_lossy()),
        "a dot is a spelling of a place, and a tab names the place"
    );
}

#[test]
fn m_s_sends_the_file_the_cursor_and_the_selection() {
    use std::cell::RefCell;
    use std::rc::Rc;
    let mut ed = test_ed("fn a() {\n    body();\n}");
    ed.bs_mut().buf.name = Some(PathBuf::from("/tmp/rano_send.rs"));
    press(&mut ed, KeyCode::Char('s'), Mods::ALT);
    assert!(ed.status_text().unwrap().starts_with("Nowhere to send"));
    let got: Rc<RefCell<Vec<crate::send::SendEvent>>> = Rc::default();
    let sink = got.clone();
    ed.on_send = Some(Box::new(move |e| {
        sink.borrow_mut().push(e.clone());
        Ok("sent".into())
    }));
    ed.bs_mut().cursor = Pos { row: 1, col: 4 };
    press(&mut ed, KeyCode::Char('s'), Mods::ALT);
    // A selection from (0, 3) to (1, 8): `a() {\n    body`.
    ed.bs_mut().cursor = Pos { row: 0, col: 3 };
    ed.bs_mut().mark = Some(Pos { row: 0, col: 3 });
    ed.bs_mut().cursor = Pos { row: 1, col: 8 };
    press(&mut ed, KeyCode::Char('s'), Mods::ALT);
    assert_eq!(ed.status_text().as_deref(), Some("sent"));
    let got = got.borrow();
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].cursor, crate::send::Point { line: 2, column: 5 });
    assert_eq!(got[0].selection, None);
    assert!(got[0].path.as_deref().unwrap().ends_with("rano_send.rs"));
    let s = got[1].selection.as_ref().expect("a selection");
    assert_eq!((s.start.line, s.start.column), (1, 4));
    assert_eq!((s.end.line, s.end.column), (2, 9));
    assert_eq!(s.text, "a() {\n    body");
}

#[test]
fn send_command_gets_the_event_as_json_and_in_its_environment() {
    let d = temp_dir("send_cmd");
    let out = d.0.join("out.txt");
    let cmd = format!(
        "{{ echo \"$RANO_FILE|$RANO_LINE|$RANO_COLUMN\"; cat; }} > '{}.tmp' && mv '{0}.tmp' '{0}'",
        out.display()
    );
    let mut send = crate::send_ctrl::command_sender(cmd);
    let e = crate::send::SendEvent {
        path: Some(PathBuf::from("/x/y.rs")),
        cursor: crate::send::Point { line: 4, column: 2 },
        selection: None,
        modified: false,
        ask: None,
    };
    assert_eq!(send(&e).unwrap(), "Sent line 4, column 2");
    let deadline = Instant::now() + crate::timing::wait_budget(Duration::from_secs(5));
    while !out.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let text = fs::read_to_string(&out).expect("the command ran");
    let (env, json) = text.split_once('\n').unwrap();
    assert_eq!(env, "/x/y.rs|4|2");
    let v: serde_json::Value = serde_json::from_str(json.trim()).unwrap();
    assert_eq!(v["cursor"]["line"], 4);
    assert_eq!(v["path"], "/x/y.rs");
}

#[test]
fn a_startup_position_is_centred() {
    // 500 lines in a 20-row viewport; the target has room above and below, which
    // is what makes centring mean anything — at the file's end the clamp wins.
    let mut ed = ed_with_lines(500);
    ed.text_h = 20;
    ed.show_line_numbers = false;
    ed.text_w = 40;
    ed.bs_mut().goto = Some(Pos { row: 249, col: 0 });
    ed.ensure_wrap_prefix();
    ed.apply_startup_pos();
    assert_eq!(ed.bs().cursor, Pos { row: 249, col: 0 });
    assert_eq!(ed.bs().goto, None, "applied once");
    assert_eq!(ed.bs().scroll, 239, "249 - text_h/2");
    let vis = ed.visual_pos(Pos { row: 249, col: 0 });
    assert_eq!(
        vis - ed.bs().scroll,
        10,
        "the target's offset into the viewport"
    );
}

#[test]
fn centring_clamps_at_both_ends() {
    // Near the start there is nothing above, so it is as centred as the file allows.
    let mut ed = ed_with_lines(100);
    ed.text_h = 20;
    ed.bs_mut().goto = Some(Pos { row: 1, col: 0 });
    ed.ensure_wrap_prefix();
    ed.apply_startup_pos();
    assert_eq!(ed.bs().scroll, 0, "no blank space above the first line");
    let mut ed = ed_with_lines(100);
    ed.text_h = 20;
    ed.bs_mut().goto = Some(Pos { row: 99, col: 0 });
    ed.ensure_wrap_prefix();
    ed.apply_startup_pos();
    assert_eq!(ed.bs().scroll, 80, "100 rows - 20 visible");
}

#[test]
fn centring_counts_visual_rows_when_wrapped() {
    // One long line above the target occupies several visual rows, so the scroll is
    // counted in those and centring must use the visual row.
    let tail: String = (0..40).map(|i| format!("tail {i}\n")).collect();
    let mut ed = test_ed(&format!("{}\ntarget\n{tail}", "x".repeat(120)));
    ed.text_h = 10;
    ed.text_w = 20;
    ed.show_line_numbers = false;
    ed.ensure_wrap_prefix();
    let seg = ed.seg_count(0);
    assert!(seg >= 6, "the long line wraps into {seg} rows");
    ed.bs_mut().goto = Some(Pos { row: 20, col: 0 });
    ed.apply_startup_pos();
    let vis = ed.visual_pos(Pos { row: 20, col: 0 });
    // The buffer row is 20, the visual row far below: using the buffer row would
    // put the view `seg` rows off.
    assert_eq!(
        vis,
        seg + 19,
        "the long line's segments plus the rows between"
    );
    assert_eq!(ed.bs().scroll, vis - 5, "centred in VISUAL rows");
}

#[test]
fn a_position_waits_for_its_row_to_arrive() {
    // A row a million lines in arrives long after the first frame; clamping to
    // what has arrived would open the file in the wrong place.
    let mut ed = ed_with_lines(10);
    ed.text_h = 10;
    ed.bs_mut().goto = Some(Pos {
        row: 999_999,
        col: 0,
    });
    ed.apply_startup_pos();
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 0 }, "not moved");
    assert_eq!(
        ed.bs().goto,
        Some(Pos {
            row: 999_999,
            col: 0
        }),
        "still pending"
    );
    ed.bs_mut()
        .buf
        .extend_rows((0..1_000_000).map(|i| format!("r{i}").chars().collect()));
    ed.ensure_wrap_prefix();
    ed.apply_startup_pos();
    assert_eq!(ed.bs().cursor.row, 999_999);
    assert_eq!(ed.bs().goto, None);
    assert_eq!(
        ed.bs().scroll,
        999_999 - 5,
        "centred once the row was there"
    );
}

#[test]
fn a_column_is_clamped_to_the_line() {
    let mut ed = ed_with_lines(10);
    ed.text_h = 10;
    ed.bs_mut().goto = Some(Pos { row: 2, col: 999 });
    ed.ensure_wrap_prefix();
    ed.apply_startup_pos();
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 2, col: 6 },
        "\"line 3\" is 6 chars"
    );
}

#[test]
fn no_position_leaves_the_editor_alone() {
    let mut ed = ed_with_lines(50);
    ed.text_h = 10;
    ed.apply_startup_pos();
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 0 });
    assert_eq!(ed.bs().scroll, 0);
}

#[test]
fn the_extended_wrap_table_agrees_with_a_full_rebuild() {
    // The loader appends rows and the table is extended, not rebuilt: drive both
    // paths over the same appends and compare, against the summed table too.
    let mut ed = test_ed("seed");
    ed.show_line_numbers = false;
    ed.text_w = 12;
    ed.ensure_wrap_prefix();

    for batch in 0..8 {
        let was = ed.bs().buf.row_count();
        let added: Vec<Vec<char>> = (0..7)
            .map(|i| {
                format!("b{batch}r{i}{}", "x".repeat(i * 5))
                    .chars()
                    .collect()
            })
            .collect();
        ed.bs_mut().buf.extend_rows(added);
        ed.bs_mut().wrap_extend_from = Some(if was <= 1 { 0 } else { was });
        ed.bs_mut().edit_gen = ed.bs().edit_gen.wrapping_add(1);
        ed.ensure_wrap_prefix();
        let extended_prefix = ed.bs().wrap_prefix.snapshot();
        let extended_rows = ed.bs().wrap_rows.clone();
        assert_eq!(
            extended_prefix,
            ed.wrap_prefix_reference(),
            "batch {batch}: the extended table disagrees with a full rebuild"
        );

        // Now the same buffer, forced down the full-rebuild path.
        ed.bs_mut().wrap_extend_from = None;
        ed.bs_mut().wrap_lines = 0;
        ed.bs_mut().wrap_edit = None;
        ed.ensure_wrap_prefix();
        assert_eq!(
            ed.bs().wrap_prefix.snapshot(),
            extended_prefix,
            "batch {batch}: the rebuilt table disagrees with the extended one"
        );
        assert_eq!(
            ed.bs().wrap_rows,
            extended_rows,
            "batch {batch}: row geometry differs"
        );
        assert_eq!(
            ed.bs().wrap_prefix.len(),
            ed.bs().buf.row_count() + 1,
            "batch {batch}: prefix length"
        );
    }
}

#[test]
fn the_incremental_wrap_table_agrees_with_a_full_rebuild() {
    let text: String = (0..40)
        .map(|i| format!("{}{}\n", i, "x".repeat(i * 3)))
        .collect();
    let mut ed = test_ed(&text);
    ed.show_line_numbers = false;
    ed.text_w = 12;
    ed.ensure_wrap_prefix();

    for (row, extra) in [(0usize, 30usize), (17, 40), (39, 60)] {
        ed.bs_mut().cursor = Pos { row, col: 0 };
        for _ in 0..extra {
            ed.insert_char('y');
        }
        ed.ensure_wrap_prefix();
        let incremental = ed.bs().wrap_prefix.snapshot();
        let rows = ed.bs().wrap_rows.clone();
        assert_eq!(
            incremental,
            ed.wrap_prefix_reference(),
            "row {row}: one edited row moved another row's visual row"
        );
        // The same buffer, forced down the full-rebuild path.
        ed.bs_mut().wrap_edit = None;
        ed.bs_mut().wrap_lines = 0;
        ed.ensure_wrap_prefix();
        assert_eq!(
            ed.bs().wrap_prefix.snapshot(),
            incremental,
            "row {row}: the incremental table disagrees with a full rebuild"
        );
        assert_eq!(ed.bs().wrap_rows, rows, "row {row}: row geometry differs");
    }
}

/// Everything the table answers, after every kind of edit there is, against the whole-table
/// build: a keystroke in one row, an insert, a removal, a multi-row splice, the loader's append,
/// a width change, wrap off and on, and an undo.
#[test]
fn the_wrap_table_answers_what_a_full_rebuild_answers() {
    use proptest::prelude::*;
    use proptest::test_runner::{Config as Runner, TestRunner};

    /// Rows a buffer can hold: empty, plain, long enough to wrap, wide, and tabbed.
    fn a_row() -> impl Strategy<Value = Vec<char>> {
        prop_oneof![
            Just(Vec::new()),
            (0..24usize).prop_map(|n| vec!['a'; n]),
            (0..10usize).prop_map(|n| vec!['x'; n * 7]),
            (0..6usize).prop_map(|n| vec!['中'; n]),
            (0..8usize).prop_map(|n| {
                let mut row = vec!['\t'];
                row.extend(vec!['b'; n]);
                row
            }),
        ]
    }

    /// One thing a person can do to a buffer, and the row in it they do it at.
    #[derive(Debug, Clone)]
    enum Op {
        Type(usize, char),
        Backspace(usize),
        Newline(usize),
        Delete(usize, bool),
        SetRow(usize, Vec<char>),
        InsertRow(usize, Vec<char>),
        RemoveRow(usize),
        Splice(usize, usize),
        Append(Vec<Vec<char>>),
        Width(usize),
        ToggleWrap,
        Undo,
    }

    fn an_op() -> impl Strategy<Value = Op> {
        prop_oneof![
            (0..12usize, prop_oneof![Just('q'), Just('中'), Just('\t')])
                .prop_map(|(row, ch)| Op::Type(row, ch)),
            (0..12usize).prop_map(Op::Backspace),
            (0..12usize).prop_map(Op::Newline),
            (0..12usize, any::<bool>()).prop_map(|(row, end)| Op::Delete(row, end)),
            (0..12usize, a_row()).prop_map(|(row, chars)| Op::SetRow(row, chars)),
            (0..12usize, a_row()).prop_map(|(row, chars)| Op::InsertRow(row, chars)),
            (0..12usize).prop_map(Op::RemoveRow),
            (0..12usize, 0..12usize).prop_map(|(a, b)| Op::Splice(a, b)),
            prop::collection::vec(a_row(), 1..4).prop_map(Op::Append),
            (1..30usize).prop_map(Op::Width),
            Just(Op::ToggleWrap),
            Just(Op::Undo),
        ]
    }

    fn apply(ed: &mut Editor, op: &Op) {
        let n = ed.bs().buf.row_count();
        let at = |x: usize| if n == 0 { 0 } else { x % n };
        match op {
            Op::Type(row, ch) => {
                let p = ed.bs().buf.clamp(Pos {
                    row: at(*row),
                    col: usize::MAX,
                });
                ed.bs_mut().cursor = p;
                ed.insert_char(*ch);
            }
            Op::Backspace(row) => {
                let p = ed.bs().buf.clamp(Pos {
                    row: at(*row),
                    col: usize::MAX,
                });
                ed.bs_mut().cursor = p;
                ed.backspace();
            }
            Op::Newline(row) => {
                let p = ed.bs().buf.clamp(Pos {
                    row: at(*row),
                    col: usize::MAX,
                });
                ed.bs_mut().cursor = p;
                ed.newline();
            }
            // One row's character, or the join with the next row when the cursor sits at the end.
            Op::Delete(row, end) => {
                let p = ed.bs().buf.clamp(Pos {
                    row: at(*row),
                    col: if *end { usize::MAX } else { 0 },
                });
                ed.bs_mut().cursor = p;
                ed.delete_at();
            }
            Op::SetRow(row, chars) => {
                let row = at(*row);
                ed.bs_mut().buf.set_row(row, chars.clone());
                ed.edit_invalidate_row(row);
            }
            Op::InsertRow(row, chars) => {
                ed.bs_mut().buf.insert_row(at(*row), chars.clone());
                ed.edit_invalidate();
            }
            Op::RemoveRow(row) => {
                if n > 1 {
                    ed.bs_mut().buf.remove_row(at(*row));
                    ed.edit_invalidate();
                }
            }
            Op::Splice(a, b) => {
                let (a, b) = (at(*a), at(*b));
                let (a, b) = (a.min(b), a.max(b) + 1);
                ed.bs_mut()
                    .buf
                    .splice_rows(a, b, vec![vec!['s'], vec!['中', '中'], Vec::new()]);
                ed.edit_invalidate();
            }
            // The loader's path: rows arrive, the table extends instead of rebuilding.
            Op::Append(rows) => {
                let was = ed.bs().buf.row_count();
                ed.bs_mut().buf.extend_rows(rows.clone());
                let k = if was <= 1 {
                    0
                } else {
                    was.min(ed.bs().wrap_rows.len())
                };
                ed.bs_mut().wrap_extend_from = Some(k);
                ed.bs_mut().edit_gen = ed.bs().edit_gen.wrapping_add(1);
            }
            Op::Width(w) => ed.text_w = *w,
            Op::ToggleWrap => ed.wrap = !ed.wrap,
            Op::Undo => ed.undo(),
        }
    }

    /// Every answer a frame reads, against the table summed by hand from the rows.
    fn agree(ed: &Editor, case: &str) {
        if !ed.wrap {
            // With wrap off nothing may be read from the table; it is dropped, not kept stale.
            assert!(
                ed.bs().wrap_prefix.is_empty(),
                "{case}: a table survived wrap being turned off"
            );
            return;
        }
        let want = ed.wrap_prefix_reference();
        assert_eq!(ed.bs().wrap_prefix.snapshot(), want, "{case}: entries");
        // The reference is built by the same measuring as the table, so on its own it cannot see a
        // wrong "this row needs no measuring" - which is what the table's arithmetic rests on.
        // Ask the cluster walk about every row instead. No row here holds a control character,
        // which the affine path has always counted as one column.
        for r in 0..ed.bs().buf.row_count() {
            let row = ed.bs().buf.row(r);
            let walked = crate::width::segments(row, ed.tab_width, ed.view_w()).len();
            assert_eq!(ed.seg_count(r), walked, "{case}: row {r} segments");
        }
        assert_eq!(ed.bs().wrap_prefix.len(), want.len(), "{case}: length");
        let total = want[want.len() - 1];
        assert_eq!(ed.bs().wrap_prefix.total(), total, "{case}: total");
        for (r, starts_at) in want.iter().enumerate().take(want.len() - 1) {
            assert_eq!(
                ed.visual_pos(Pos { row: r, col: 0 }),
                *starts_at,
                "{case}: row {r} starts at visual row {starts_at}"
            );
        }
        // The search the table replaced, run on the table it used to search.
        let by_search = |v: usize| {
            let v = v.min(total.saturating_sub(1));
            let r = match want.binary_search(&v) {
                Ok(i) => i,
                Err(i) => i.saturating_sub(1),
            };
            (r, v - want[r])
        };
        for v in 0..=total {
            assert_eq!(
                ed.buf_row_of_visual(v),
                by_search(v),
                "{case}: visual row {v} of {total}"
            );
        }
        assert_eq!(
            ed.buf_row_of_visual(usize::MAX),
            by_search(usize::MAX),
            "{case}: past the last visual row"
        );
    }

    let strategy = (
        prop_oneof![
            prop::collection::vec(a_row(), 0..12),
            prop::collection::vec(a_row(), 0..2),
        ],
        prop::collection::vec(an_op(), 1..16),
    );
    let mut runner = TestRunner::new(Runner::default());
    runner
        .run(&strategy, |(rows, steps)| {
            let text: String = rows
                .iter()
                .map(|r| r.iter().collect::<String>())
                .collect::<Vec<String>>()
                .join("\n");
            let mut ed = test_ed(&text);
            ed.show_line_numbers = false;
            ed.text_w = 1 + rows.len() * 3;
            ed.ensure_wrap_prefix();
            for (i, op) in steps.iter().enumerate() {
                let case = format!("{i}: {op:?}");
                apply(&mut ed, op);
                ed.ensure_wrap_prefix();
                agree(&ed, &case);
            }
            Ok(())
        })
        .expect("the table must answer what a full rebuild answers");
}

/// A row of one-column characters stores no geometry: its segment count is `len().div_ceil(vw)`.
/// That arithmetic is only true while every character is one column and its own cluster, so a
/// wide glyph, a tab or a combining mark has to keep the measured segments. Both the table and
/// the renderer read char index as display column on the strength of it.
#[test]
fn a_narrow_row_needs_no_segments_and_a_wide_one_keeps_them() {
    // Nine "e" with a combining acute: 18 characters, 9 columns - the affine answer is 3 visual
    // rows where the walk gives 2.
    let marks = "e\u{301}".repeat(9);
    let text = format!("ascii row\ncafé row\n日本語日本語\nеда row\n{marks}\ntab\there\n");
    let mut ed = test_ed(&text);
    ed.show_line_numbers = false;
    ed.text_w = 8;
    ed.ensure_wrap_prefix();
    let simple = (0..ed.bs().buf.row_count())
        .map(|r| ed.row_is_simple(r).expect("a measured row"))
        .collect::<Vec<bool>>();
    assert_eq!(
        simple,
        [true, true, false, true, false, false],
        "only a row every character of which is one column may skip measuring"
    );
    // And the table is what the cluster walk says, row by row: a wrong `true` above would take the
    // arithmetic answer - one visual row for 日本語日本語, where the walk needs two.
    for r in 0..ed.bs().buf.row_count() {
        let row = ed.bs().buf.row(r);
        let walked = crate::width::segments(row, ed.tab_width, ed.view_w()).len();
        assert_eq!(ed.seg_count(r), walked, "row {r} segments");
    }
}

/// A row's geometry is stored per row, so an edit that only moves rows must not measure them
/// again. A lie in one of those rows is kept by a move and overwritten by a rebuild, which is
/// the only way a test can see which of the two ran.
#[test]
fn enter_moves_the_rows_below_the_split_without_measuring_them() {
    let text: String = (0..40).map(|i| format!("row {i}\n")).collect();
    let mut ed = test_ed(&text);
    ed.show_line_numbers = false;
    ed.text_w = 12;
    ed.ensure_wrap_prefix();
    ed.bs_mut().wrap_rows[30].w = 999;

    ed.bs_mut().cursor = Pos { row: 5, col: 2 };
    ed.newline();
    ed.ensure_wrap_prefix();

    assert_eq!(
        ed.bs().wrap_rows[31].w,
        999,
        "Enter measured a row below the split instead of moving it"
    );
}

#[test]
fn joining_two_rows_moves_the_rows_below_without_measuring_them() {
    let text: String = (0..40).map(|i| format!("row {i}\n")).collect();
    let mut ed = test_ed(&text);
    ed.show_line_numbers = false;
    ed.text_w = 12;
    ed.ensure_wrap_prefix();
    ed.bs_mut().wrap_rows[30].w = 999;

    ed.bs_mut().cursor = Pos { row: 5, col: 0 };
    ed.backspace();
    ed.ensure_wrap_prefix();

    assert_eq!(
        ed.bs().wrap_rows[29].w,
        999,
        "Backspace measured a row below the join instead of moving it"
    );
}

/// Backspacing a one-character row empties it, and the buffer drops the row: the same move, one
/// row shorter out of the middle of the file.
#[test]
fn a_row_that_backspace_removed_costs_the_rows_below_a_move() {
    let mut rows: Vec<String> = (0..40).map(|_| "x".repeat(12)).collect();
    rows[5] = "z".to_string();
    let mut ed = test_ed(&rows.join("\n"));
    ed.show_line_numbers = false;
    ed.text_w = 12;
    ed.ensure_wrap_prefix();
    ed.bs_mut().wrap_rows[30].w = 999;

    ed.bs_mut().cursor = Pos { row: 5, col: 1 };
    ed.backspace();
    ed.ensure_wrap_prefix();

    assert_eq!(
        ed.bs().buf.row_count(),
        39,
        "the emptied row should be gone"
    );
    assert_eq!(
        ed.bs().wrap_rows[29].w,
        999,
        "Backspace measured a row below the row it removed"
    );
}

/// The table is patched for the edit it was told about, and only that one. Two rows changing
/// with no frame between them means the first one's row is not in the table, so it must be
/// rebuilt rather than patched from an edit that only names the second.
#[test]
fn a_second_edit_before_a_frame_rebuilds_the_table() {
    let text: String = (0..20).map(|_| format!("{}\n", "x".repeat(12))).collect();
    let mut ed = test_ed(&text);
    ed.show_line_numbers = false;
    ed.text_w = 12;
    ed.ensure_wrap_prefix();

    for row in [1, 9] {
        ed.bs_mut().cursor = Pos { row, col: 0 };
        ed.insert_char('y');
    }
    ed.ensure_wrap_prefix();

    assert_eq!(
        ed.bs().wrap_prefix.snapshot(),
        ed.wrap_prefix_reference(),
        "the table patched the second edit and kept a stale entry for the first"
    );
}

/// Every visual row maps back to the buffer row it is a part of, and forward again: the two
/// directions are the search and the sum, and a table whose search is off by one sends the
/// cursor to the wrong row.
#[test]
fn every_visual_row_maps_back_to_the_row_it_is_on() {
    let text: String = (0..40)
        .map(|i| format!("{}{}\n", "中".repeat(i % 5), "x".repeat(i * 2)))
        .collect();
    let mut ed = test_ed(&text);
    ed.show_line_numbers = false;
    ed.text_w = 7;
    ed.ensure_wrap_prefix();
    let total = ed.bs().wrap_prefix.total();
    assert!(total > ed.bs().buf.row_count(), "the rows wrap into more");
    for r in 0..ed.bs().buf.row_count() {
        for seg in 0..ed.seg_count(r) {
            let (lo, _) = ed.seg_chars(r, seg);
            let v = ed.visual_pos(Pos { row: r, col: lo });
            assert_eq!(
                ed.buf_row_of_visual(v),
                (r, seg),
                "row {r} segment {seg} is visual row {v}"
            );
        }
    }
    assert_eq!(
        ed.buf_row_of_visual(total - 1).0,
        ed.bs().buf.row_count() - 1
    );
}

#[test]
fn a_row_that_stops_wrapping_is_still_measured_once() {
    let mut ed = test_ed(&format!("{}\nshort", "a".repeat(30)));
    ed.show_line_numbers = false;
    ed.text_w = 10;
    ed.ensure_wrap_prefix();
    assert_eq!(
        ed.bs().wrap_prefix.snapshot(),
        vec![0, 3, 4],
        "30 cols → 3 visual rows"
    );
    ed.bs_mut().cursor = Pos { row: 0, col: 30 };
    for _ in 0..25 {
        press(&mut ed, KeyCode::Backspace, Mods::NONE);
    }
    ed.ensure_wrap_prefix();
    assert_eq!(
        ed.bs().wrap_prefix.snapshot(),
        vec![0, 1, 2],
        "5 cols → 1 visual row"
    );
}

/// Scrolling must re-highlight: the grid is a window over the viewport, and rows
/// revealed after the first frame would otherwise be drawn plain.
#[test]
fn scrolling_far_re_highlights_the_new_viewport() {
    let text: String = (0..600)
        .map(|i| format!("## Section {i}\n\n- [ ] task {i}\n\n"))
        .collect();
    let mut ed = named_ed(&text, "TODO.md");
    ed.show_line_numbers = false;
    ed.text_w = 60;
    ed.text_h = 20;
    ed.ensure_wrap_prefix();
    ed.ensure_highlight();
    assert!(
        ed.bs().hl.style_at(Pos { row: 4, col: 0 }).is_some(),
        "the first viewport is highlighted"
    );

    let far = 1500;
    ed.bs_mut().scroll = far;
    ed.bs_mut().cursor = Pos { row: far, col: 0 };
    ed.ensure_wrap_prefix();
    ed.ensure_highlight();

    let win = ed
        .bs()
        .hl
        .styled_window()
        .expect("a window, not a whole-document refresh");
    assert!(
        win.rows.0 <= far && far + ed.text_h <= win.rows.1 + 1,
        "the highlight window {win:?} does not cover the viewport at \
         {far}..{} — those rows would be drawn plain",
        far + ed.text_h
    );
}

#[test]
fn an_edit_highlights_on_the_frame_not_per_key() {
    let text: String = (0..60_000)
        .map(|i| format!("pub fn f{i}(x: usize) -> usize {{ x + {i} }}\n"))
        .collect();
    assert!(text.len() > 2 << 20, "{} bytes", text.len());
    let mut ed = test_ed(&text);
    ed.bs_mut().buf.name = Some(std::path::PathBuf::from("big.rs"));
    ed.show_line_numbers = false;
    ed.text_w = 100;
    ed.text_h = 40;

    assert_eq!(
        ed.bs().hl.styled_window(),
        None,
        "open must not highlight a whole big file"
    );
    assert_eq!(ed.bs().hl.style_at(Pos { row: 5, col: 0 }), None);

    ed.ensure_highlight();
    let win = ed
        .bs()
        .hl
        .styled_window()
        .expect("a window, not the whole buffer");
    let rows = win.rows.1 - win.rows.0;
    assert!(
        rows < 500,
        "the window must be the viewport plus a margin, got {rows} rows of {}",
        ed.bs().buf.row_count()
    );
    assert!(ed.bs().hl.style_at(Pos { row: 5, col: 0 }).is_some());

    ed.bs_mut().cursor = Pos { row: 3, col: 0 };
    for _ in 0..5 {
        ed.insert_char('y');
    }
    ed.ensure_highlight();
    assert!(ed.bs().hl.styled_window().is_some());
    let before = ed.bs().hl.styled_window();
    ed.ensure_highlight();
    assert_eq!(ed.bs().hl.styled_window(), before);
}

#[test]
fn wrap_disables_horizontal_scroll() {
    let mut ed = test_ed(&"a".repeat(40));
    ed.show_line_numbers = false;
    ed.text_w = 10;
    ed.bs_mut().cursor = Pos { row: 0, col: 40 };
    ed.adjust_scroll_x();
    assert_eq!(
        ed.bs().scroll_x,
        0,
        "wrap on: lines wrap, no sideways scroll"
    );
    ed.wrap = false;
    ed.adjust_scroll_x();
    assert_eq!(ed.bs().scroll_x, 31);
}

#[test]
fn adjust_scroll_keeps_cursor_visible_with_wrap() {
    let text: String = (0..10)
        .map(|i| format!("{}{}\n", i, "a".repeat(29)))
        .collect();
    let mut ed = test_ed(&text);
    ed.show_line_numbers = false;
    ed.text_w = 10;
    ed.text_h = 6;
    ed.bs_mut().cursor = Pos { row: 5, col: 29 }; // visual row 5*3 + 2 = 17
    ed.adjust_scroll(ed.text_h);
    assert_eq!(ed.bs().scroll, 12);
}

#[test]
fn wheel_scrolls_visual_rows_with_wrap() {
    let text: String = (0..10)
        .map(|i| format!("{}{}\n", i, "a".repeat(29)))
        .collect();
    let mut ed = test_ed(&text);
    ed.show_line_numbers = false;
    ed.text_w = 10;
    ed.text_h = 6;
    assert!(ed.handle_mouse(me(MouseKind::WheelDown, 0, 0)));
    assert_eq!(ed.bs().scroll, 3);
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 1, col: 0 },
        "pinned to the viewport top"
    );
    assert!(ed.handle_mouse(me(MouseKind::WheelDown, 0, 0)));
    assert_eq!(ed.bs().scroll, 6);
    assert_eq!(ed.bs().cursor, Pos { row: 2, col: 0 });
}

#[test]
fn move_up_down_cross_wrap_segments() {
    let mut ed = test_ed(&format!("{}\n{}", "a".repeat(25), "b".repeat(5)));
    ed.show_line_numbers = false;
    ed.text_w = 10;
    ed.bs_mut().cursor = Pos { row: 1, col: 2 };
    press(&mut ed, KeyCode::Up, Mods::NONE);
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 0, col: 22 },
        "up: same col on the visual row above"
    );
    press(&mut ed, KeyCode::Up, Mods::NONE);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 12 });
    press(&mut ed, KeyCode::Up, Mods::NONE);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 2 });
    press(&mut ed, KeyCode::Up, Mods::NONE);
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 0, col: 2 },
        "top of the buffer: no move"
    );
    press(&mut ed, KeyCode::Down, Mods::NONE);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 12 });
    press(&mut ed, KeyCode::Down, Mods::NONE);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 22 });
    press(&mut ed, KeyCode::Down, Mods::NONE);
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 1, col: 2 },
        "down: crosses into the next buffer row"
    );
}

#[test]
fn home_end_use_visual_rows_with_wrap() {
    let mut ed = test_ed(&"a".repeat(25));
    ed.show_line_numbers = false;
    ed.text_w = 10;
    ed.bs_mut().cursor = Pos { row: 0, col: 15 }; // visual row 1
    press(&mut ed, KeyCode::Home, Mods::NONE);
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 0, col: 10 },
        "Home = start of the visual row"
    );
    press(&mut ed, KeyCode::End, Mods::NONE);
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 0, col: 20 },
        "End = end of the visual row"
    );
}

#[test]
fn page_keys_move_visual_rows_with_wrap() {
    let text: String = (0..10)
        .map(|i| format!("{}{}\n", i, "a".repeat(29)))
        .collect();
    let mut ed = test_ed(&text);
    ed.show_line_numbers = false;
    ed.text_w = 10;
    ed.text_h = 6;
    ed.bs_mut().cursor = Pos { row: 5, col: 0 }; // visual row 15
    press(&mut ed, KeyCode::PageUp, Mods::NONE);
    assert_eq!(ed.bs().cursor, Pos { row: 3, col: 10 });
    press(&mut ed, KeyCode::PageDown, Mods::NONE);
    assert_eq!(ed.bs().cursor, Pos { row: 5, col: 0 });
}

#[test]
fn mouse_pos_maps_visual_rows_with_wrap() {
    let mut ed = test_ed(&format!("{}\n{}", "a".repeat(25), "b".repeat(5)));
    ed.show_line_numbers = false;
    ed.text_w = 10;
    ed.text_h = 10;
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 2, 3)));
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 13 });
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 4, 2)));
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 2 });
}

#[test]
fn tick_status_reports_clear() {
    let mut ed = test_ed("hi");
    ed.status = Some(Flash {
        text: "x".to_string(),
        until: Instant::now() - Duration::from_secs(1),
    });
    assert!(ed.tick_status());
    assert!(ed.status.is_none());
    assert!(!ed.tick_status());
}

#[test]
fn config_tab_width_used() {
    let mut buf = Buffer::new();
    buf.set_rows(vec!["a\tb".chars().collect()]);
    let cfg = config::Config {
        tab_width: 4,
        ..config::Config::default()
    };
    let mut ed = Editor::new(buf, cfg);
    assert_eq!(ed.tab_width, 4);
    ed.wrap = false; // horizontal scrolling needs wrap off
    ed.show_line_numbers = false;
    ed.text_w = 4;
    ed.bs_mut().cursor = Pos { row: 0, col: 3 };
    ed.adjust_scroll_x();
    // "a\tb" at tw 4 is 5 display cols; 5 >= 0 + 4 → scroll_x = 5 + 1 - 4
    assert_eq!(ed.bs().scroll_x, 2);
}

#[test]
fn config_line_numbers_seeded() {
    let cfg = config::Config {
        line_numbers: true,
        ..config::Config::default()
    };
    let ed = Editor::new(Buffer::new(), cfg);
    assert!(ed.show_line_numbers);
    assert_eq!(ed.config.tab_width, 4, "a tab is drawn four columns wide");
    assert_eq!(ed.config.indent, config::Indent::Spaces);
    assert_eq!(ed.config.indent_size, 4, "and a Tab inserts four spaces");
}

#[test]
fn auto_indent_copies_indent() {
    let mut buf = Buffer::new();
    buf.set_rows(vec!["    foo".chars().collect()]);
    let cfg = config::Config {
        auto_indent: true,
        ..config::Config::default()
    };
    let mut ed = Editor::new(buf, cfg);
    ed.bs_mut().cursor = Pos { row: 0, col: 7 };
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(lines(&ed), vec!["    foo", "    "]);
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 4 });
}

/// The one-pass scan must agree with the obvious one: GCD 1 exits early, and that
/// claim is checked against a reference reaching every branch.
#[test]
fn indent_unit_matches_the_reference_scan() {
    fn reference(text: &str) -> String {
        let lines: Vec<&str> = text.split('\n').collect();
        if lines.iter().any(|l| l.starts_with('\t')) {
            return "\t".to_string();
        }
        let mut counts: Vec<usize> = lines
            .iter()
            .filter_map(|l| {
                let n = l.len() - l.trim_start_matches(' ').len();
                (n > 0).then_some(n)
            })
            .collect();
        if counts.is_empty() {
            return "    ".to_string();
        }
        counts.sort();
        let mut unit = counts[0];
        for n in &counts {
            let (mut a, mut b) = (unit, *n);
            while b != 0 {
                let t = b;
                b = a % b;
                a = t;
            }
            unit = a;
        }
        // Nothing to detect: the fallback is the configured size.
        if unit <= 1 || unit > 8 {
            return "    ".to_string();
        }
        " ".repeat(unit)
    }

    for (label, text) in [
        ("flat", "a\nb\nc"),
        ("tab", "a\n\tb"),
        ("tab late", &format!("{}x\n\tlate", "a\n".repeat(500))),
        ("four", "    a\n    b\n        c"),
        ("eight", "        a\n        b"),
        ("mixed 4/8", "    a\n        b\n    c"),
        ("two", "  a\n    b\n  c"),
        ("one early", " a\n  b\n    c"),
        ("one last", &format!("{}\n a", "    row\n".repeat(200))),
        ("nine", "         a\n         b"),
        ("blank lines", "\n\n    a\n\n"),
        ("single", "    only"),
    ] {
        // The scan is what `indent = auto` asks for; the default is a setting.
        let mut ed = test_ed(text);
        ed.config.indent = config::Indent::Auto;
        ed.config.indent_size = 4;
        assert_eq!(
            ed.indent_unit(),
            reference(text),
            "{label}: one-pass disagrees with the reference"
        );
    }
}

#[test]
fn auto_indent_off_by_config() {
    let mut ed = test_ed("    foo");
    ed.config.auto_indent = false;
    ed.bs_mut().cursor = Pos { row: 0, col: 7 };
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(lines(&ed), vec!["    foo", ""]);
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 0 });
}

#[test]
fn auto_indent_on_by_default_and_electric_after_brace() {
    let mut ed = test_ed("    foo");
    ed.bs_mut().cursor = Pos { row: 0, col: 7 };
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(lines(&ed), vec!["    foo", "    "]);
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 4 });
    let mut ed = test_ed("    if x {");
    ed.bs_mut().cursor = Pos { row: 0, col: 10 };
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(lines(&ed), vec!["    if x {", "        "]);
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 8 });
}

#[test]
fn mouse_click_drag_and_wheel() {
    let mut ed = test_ed("hello\nworld\n3\n4\n5\n6\n");
    ed.show_line_numbers = true;
    ed.text_w = 40;
    ed.text_h = 10;
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 2, 5)));
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 2 });
    assert_eq!(ed.bs().mark, Some(Pos { row: 1, col: 2 }));
    assert!(ed.handle_mouse(me(MouseKind::Drag(MouseButton::Left), 2, 4)));
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 1 });
    assert_eq!(ed.bs().mark, Some(Pos { row: 1, col: 2 }));
    ed.handle_mouse(me(MouseKind::Release(MouseButton::Left), 2, 4));
    assert_eq!(ed.bs().mark, Some(Pos { row: 1, col: 2 }));
    assert!(!ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 0, 3)));
    assert!(!ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 22, 3)));
}

/// A click places the cursor and arms nothing: leaving the anchor armed made a
/// later scroll redraw a selection.
#[test]
fn a_click_arms_no_selection_for_the_wheel_to_grow() {
    let text: String = (1..=40).map(|i| format!("L{i}\n")).collect();
    let mut ed = test_ed(&text);
    ed.text_w = 40;
    ed.text_h = 10;
    ed.bs_mut().cursor = Pos { row: 20, col: 0 };
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 3, 1)));
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 2, col: 0 },
        "the click placed it"
    );
    ed.handle_mouse(me(MouseKind::Release(MouseButton::Left), 3, 1));
    assert_eq!(ed.bs().mark, None, "a click is not a selection");
    for _ in 0..4 {
        assert!(ed.handle_mouse(me(MouseKind::WheelDown, 0, 0)));
    }
    assert_eq!(ed.bs().cursor.row, 12, "the wheel pinned the edit point");
    assert!(ed.sel_span().is_none(), "and nothing got selected");
    for _ in 0..6 {
        ed.handle_mouse(me(MouseKind::WheelUp, 0, 0));
    }
    assert!(ed.sel_span().is_none(), "nor on the way back");
    assert_eq!(ed.bs().mark, None);
}

/// nano's other half of the click: on the cursor itself it toggles the mark.
#[test]
fn a_click_on_the_cursor_itself_toggles_the_mark() {
    let mut ed = test_ed("hello\nworld\n");
    ed.text_w = 40;
    ed.text_h = 10;
    let c = ed.bs().cursor;
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 1, c.col as u16)));
    assert_eq!(ed.bs().mark, Some(c), "clicking the cursor arms the mark");
    ed.handle_mouse(me(MouseKind::Release(MouseButton::Left), 1, c.col as u16));
    assert_eq!(
        ed.bs().mark,
        Some(c),
        "and the release keeps what was asked for"
    );
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 1, c.col as u16)));
    assert_eq!(ed.bs().mark, None);
    ed.handle_mouse(me(MouseKind::Release(MouseButton::Left), 1, c.col as u16));
    assert_eq!(ed.bs().mark, None);
}

/// The wheel works in a view drawn over the text, and only on the view: a click
/// there must not move the text's cursor.
#[test]
fn the_wheel_scrolls_a_preview_and_leaves_the_text_under_it_alone() {
    let text: String = (1..=60).map(|i| format!("para {i}\n\n")).collect();
    let mut ed = test_ed(&text);
    ed.bs_mut().buf.name = Some(PathBuf::from("/tmp/rano_wheel.md"));
    ed.text_w = 40;
    ed.text_h = 10;
    press(&mut ed, KeyCode::Char('p'), Mods::ALT);
    assert!(ed.diff_view.is_some(), "a markdown preview");
    let was = (ed.bs().scroll, ed.bs().cursor, ed.bs().mark);
    assert!(ed.handle_mouse(me(MouseKind::WheelDown, 3, 3)));
    assert_eq!(ed.diff_view.as_ref().unwrap().top, 3, "the view scrolled");
    assert!(ed.handle_mouse(me(MouseKind::WheelUp, 3, 3)));
    assert_eq!(ed.diff_view.as_ref().unwrap().top, 0, "and back");
    assert_eq!(
        (ed.bs().scroll, ed.bs().cursor, ed.bs().mark),
        was,
        "the text under it did not move"
    );
    // A press in a view now starts a selection (it says so by returning true); what it must not
    // do is move the text's cursor, which is what the rest of this test checks.
    let cursor_was = ed.bs().cursor;
    let _ = ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 3, 3));
    assert_eq!(
        ed.bs().cursor,
        cursor_was,
        "the text under the view keeps its cursor"
    );
    ed.handle_mouse(me(MouseKind::Release(MouseButton::Left), 3, 3));
    assert_eq!(ed.bs().mark, None);
    assert_eq!(ed.bs().cursor, was.1);
}

#[test]
fn mouse_wheel_scrolls_view_not_cursor() {
    let text: String = (1..=30).map(|i| format!("L{i}\n")).collect();
    let mut ed = test_ed(&text);
    ed.text_h = 10; // max_scroll = 30 - 10 = 20
    ed.bs_mut().cursor = Pos { row: 4, col: 1 };
    assert!(ed.handle_mouse(me(MouseKind::WheelDown, 0, 0)));
    assert_eq!(ed.bs().scroll, 3);
    assert_eq!(ed.bs().cursor.row, 4, "wheel must not move the cursor");
    assert!(ed.handle_mouse(me(MouseKind::WheelDown, 0, 0)));
    assert_eq!(ed.bs().scroll, 6);
    assert_eq!(ed.bs().cursor.row, 6, "cursor pinned to the viewport top");
    assert!(ed.handle_mouse(me(MouseKind::WheelUp, 0, 0)));
    assert_eq!(ed.bs().scroll, 3);
    assert_eq!(ed.bs().cursor.row, 6);
    ed.bs_mut().cursor = Pos { row: 12, col: 1 };
    assert!(ed.handle_mouse(me(MouseKind::WheelUp, 0, 0)));
    assert_eq!(ed.bs().scroll, 0);
    assert_eq!(
        ed.bs().cursor.row,
        9,
        "cursor pinned to the viewport bottom"
    );
    assert!(ed.handle_mouse(me(MouseKind::WheelUp, 0, 0)));
    assert_eq!(ed.bs().scroll, 0);
    assert_eq!(ed.bs().cursor.row, 9);
    ed.bs_mut().scroll = 20;
    ed.bs_mut().cursor = Pos { row: 25, col: 1 };
    assert!(ed.handle_mouse(me(MouseKind::WheelDown, 0, 0)));
    assert_eq!(ed.bs().scroll, 20, "scroll clamped at end of file");
    assert_eq!(ed.bs().cursor.row, 25);
}

#[test]
fn expand_tilde_home() {
    let home = std::env::var("HOME").unwrap_or_default();
    assert_eq!(expand_tilde("~"), home);
    assert_eq!(expand_tilde("~/x"), format!("{home}/x"));
}

#[test]
fn expand_tilde_leaves_paths() {
    assert_eq!(expand_tilde("/a"), "/a");
    assert_eq!(expand_tilde("x~"), "x~");
    assert_eq!(expand_tilde("~user/x"), "~user/x");
    assert_eq!(expand_tilde(""), "");
}

#[test]
fn search_history_cycles() {
    let mut ed = test_ed("bar");
    press(&mut ed, KeyCode::Char('f'), Mods::CTRL);
    press_text(&mut ed, "foo");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(ed.search_hist, vec!["foo".to_string()]);
    press(&mut ed, KeyCode::Char('f'), Mods::CTRL);
    for _ in 0..3 {
        press(&mut ed, KeyCode::Backspace, Mods::NONE);
    }
    press(&mut ed, KeyCode::Up, Mods::NONE);
    let p = ed.prompt.as_ref().unwrap();
    assert_eq!(p.text, "foo");
    assert_eq!(p.cursor, 3);
    press(&mut ed, KeyCode::Down, Mods::NONE);
    let p = ed.prompt.as_ref().unwrap();
    assert_eq!(p.text, "", "past the newest entry restores the draft");
    press(&mut ed, KeyCode::Up, Mods::NONE);
    press(&mut ed, KeyCode::Up, Mods::NONE);
    let p = ed.prompt.as_ref().unwrap();
    assert_eq!(p.text, "foo", "stays on the oldest entry");
    assert!(ed.prompt.is_some());
}

#[test]
fn prompt_history_dedupes_consecutive() {
    let mut ed = test_ed("");
    for _ in 0..2 {
        press(&mut ed, KeyCode::Char('t'), Mods::CTRL);
        press_text(&mut ed, "true");
        press(&mut ed, KeyCode::Enter, Mods::NONE);
    }
    assert_eq!(ed.exec_hist, vec!["true".to_string()]);
}

#[test]
fn prompt_history_skips_empty() {
    let mut ed = test_ed("");
    press(&mut ed, KeyCode::Char('o'), Mods::CTRL);
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert!(ed.file_hist.is_empty());
}

#[test]
fn complete_path_fixture() {
    let d = temp_dir("cmpl");
    fs::write(d.0.join("alpha.txt"), "").unwrap();
    fs::create_dir_all(d.0.join("alphabet")).unwrap();
    let base = format!("{}/", d.0.display());
    let (c, opts) = complete_path(&format!("{base}alpha.txt")).unwrap();
    assert_eq!(c, format!("{base}alpha.txt"));
    assert_eq!(opts, vec!["alpha.txt".to_string()]);
    let (c, opts) = complete_path(&format!("{base}alphabet")).unwrap();
    assert_eq!(
        c,
        format!("{base}alphabet/"),
        "unique dir gains a trailing /"
    );
    assert_eq!(opts, vec!["alphabet/".to_string()]);
    let (c, opts) = complete_path(&format!("{base}alp")).unwrap();
    assert_eq!(c, format!("{base}alpha"));
    assert_eq!(opts, vec!["alpha.txt".to_string(), "alphabet/".to_string()]);
    let (c, opts) = complete_path(&format!("{base}a")).unwrap();
    assert_eq!(c, format!("{base}alpha"));
    assert_eq!(opts.len(), 2);
    assert!(complete_path(&format!("{base}zzz")).is_none());
}

#[test]
fn tab_completes_in_prompt() {
    let d = temp_dir("cmpl_prompt");
    fs::write(d.0.join("alpha.txt"), "").unwrap();
    fs::create_dir_all(d.0.join("alphabet")).unwrap();
    let mut ed = test_ed("");
    press(&mut ed, KeyCode::Char('o'), Mods::CTRL);
    press_text(&mut ed, &format!("{}/alp", d.0.display()));
    press(&mut ed, KeyCode::Tab, Mods::NONE);
    let p = ed.prompt.as_ref().unwrap();
    assert_eq!(p.text, format!("{}/alpha", d.0.display()));
    assert!(ed.prompt.is_some());
}

#[test]
fn prompt_word_motion() {
    let mut ed = test_ed("");
    press(&mut ed, KeyCode::Char('t'), Mods::CTRL);
    press_text(&mut ed, "foo bar_baz");
    press(&mut ed, KeyCode::Home, Mods::NONE);
    press(&mut ed, KeyCode::Char('f'), Mods::ALT);
    assert_eq!(ed.prompt.as_ref().unwrap().cursor, 4);
    press(&mut ed, KeyCode::Char('f'), Mods::ALT);
    assert_eq!(ed.prompt.as_ref().unwrap().cursor, 11);
    press(&mut ed, KeyCode::Char('b'), Mods::ALT);
    assert_eq!(ed.prompt.as_ref().unwrap().cursor, 4);
    press(&mut ed, KeyCode::Char('b'), Mods::ALT);
    assert_eq!(ed.prompt.as_ref().unwrap().cursor, 0);
    assert!(ed.prompt.is_some());
}

#[test]
fn prompt_ctrl_arrow_word_motion() {
    let mut ed = test_ed("");
    press(&mut ed, KeyCode::Char('t'), Mods::CTRL);
    press_text(&mut ed, "foo bar_baz");
    press(&mut ed, KeyCode::Home, Mods::NONE);
    press(&mut ed, KeyCode::Right, Mods::CTRL);
    assert_eq!(ed.prompt.as_ref().unwrap().cursor, 4);
    press(&mut ed, KeyCode::Left, Mods::CTRL);
    assert_eq!(ed.prompt.as_ref().unwrap().cursor, 0);
    assert!(ed.prompt.is_some());
}

#[test]
fn regex_search_matches_line_starts() {
    let mut ed = test_ed("ba\naba\nbar");
    ed.search_regex = true;
    press(&mut ed, KeyCode::Char('f'), Mods::CTRL);
    press_text(&mut ed, "^ba");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 0 });
    press(&mut ed, KeyCode::Char('f'), Mods::ALT);
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 2, col: 0 },
        "aba must be skipped"
    );
}

#[test]
fn case_toggle_search() {
    let mut ed = test_ed("foo\nFOO");
    press(&mut ed, KeyCode::Char('f'), Mods::CTRL);
    press_text(&mut ed, "FOO");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 0, col: 0 },
        "default is case-insensitive"
    );
    press(&mut ed, KeyCode::Char('f'), Mods::ALT);
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 0 });
    ed.bs_mut().search_matches = None; // let ^F re-open the prompt
    press(&mut ed, KeyCode::Char('f'), Mods::CTRL);
    press(&mut ed, KeyCode::Char('c'), Mods::ALT);
    assert!(ed.search_case_sensitive);
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 0 });
    assert_eq!(
        ed.bs().search_matches.as_ref().unwrap().len(),
        1,
        "case-sensitive search sees only FOO"
    );
}

#[test]
fn invalid_regex_flashes() {
    let mut ed = test_ed("abc");
    ed.search_regex = true;
    press(&mut ed, KeyCode::Char('f'), Mods::CTRL);
    press_text(&mut ed, "[");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    let st = ed.status_text().unwrap();
    assert!(st.contains("regex"), "status: {st}");
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 0, col: 0 },
        "no jump on invalid regex"
    );
    assert!(ed.bs().search_matches.is_none());
}

#[test]
fn m_c_m_r_toggle_in_prompt() {
    let mut ed = test_ed("");
    press(&mut ed, KeyCode::Char('f'), Mods::CTRL);
    press_text(&mut ed, "q");
    press(&mut ed, KeyCode::Char('c'), Mods::ALT);
    assert!(ed.search_case_sensitive);
    assert!(
        ed.status_text().unwrap().contains("Case sensitive: on"),
        "status: {}",
        ed.status_text().unwrap()
    );
    press(&mut ed, KeyCode::Char('c'), Mods::ALT);
    assert!(!ed.search_case_sensitive);
    press(&mut ed, KeyCode::Char('r'), Mods::ALT);
    assert!(ed.search_regex);
    assert!(ed.status_text().unwrap().contains("Regex: on"));
    press(&mut ed, KeyCode::Char('r'), Mods::ALT);
    assert!(!ed.search_regex);
    let p = ed.prompt.as_ref().unwrap();
    assert_eq!(p.text, "q", "toggle leaves prompt text unchanged");
    assert_eq!(p.cursor, 1);
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    press(&mut ed, KeyCode::Char('o'), Mods::CTRL);
    press(&mut ed, KeyCode::Char('c'), Mods::ALT);
    assert!(!ed.search_case_sensitive);
    let p = ed.prompt.as_ref().unwrap();
    assert!(p.text.contains('c'), "M-C must type in a WriteName prompt");
}

// Multi-buffer: open pushes or replaces, M-</M-> switch, ^X cycles over modified
// buffers.
fn buf_with(text: &str) -> Buffer {
    let mut b = Buffer::new();
    b.set_rows(text.lines().map(|l| l.chars().collect()).collect());
    b
}

#[test]
fn open_file_multibuffer_pushes() {
    let d = temp_dir("open_multi");
    let f1 = d.0.join("a.txt");
    let f2 = d.0.join("b.txt");
    fs::write(&f1, "one\ntwo").unwrap();
    fs::write(&f2, "x\ny\nz").unwrap();
    let cfg = config::Config {
        multibuffer: true,
        ..config::Config::default()
    };
    let mut ed = Editor::new(buf_with("seed"), cfg);
    press(&mut ed, KeyCode::F(8), Mods::NONE);
    assert!(ed.prompt.is_some());
    press_text(&mut ed, &f2.display().to_string());
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(ed.buffers.len(), 2);
    assert_eq!(ed.cur, 1);
    assert_eq!(lines(&ed), vec!["x", "y", "z"]);
    assert_eq!(ed.bs().buf.name, Some(f2));
}

/// An untouched scratch is replaced even with multibuffer on: the empty unnamed
/// buffer of a bare `rano` is not kept beside the file.
#[test]
fn open_file_multibuffer_replaces_an_untouched_scratch() {
    let d = temp_dir("open_scratch");
    let f = d.0.join("b.txt");
    fs::write(&f, "x\ny").unwrap();
    let cfg = config::Config {
        multibuffer: true,
        ..config::Config::default()
    };
    let mut ed = Editor::new(buf_with(""), cfg);
    ed.open_at(&f, 2, None).unwrap();
    assert_eq!(ed.buffers.len(), 1);
    assert_eq!(ed.bs().buf.name, Some(f.clone()));
    let cfg = config::Config {
        multibuffer: true,
        ..config::Config::default()
    };
    let mut ed = Editor::new(buf_with("notes"), cfg);
    ed.open_at(&f, 1, None).unwrap();
    assert_eq!(ed.buffers.len(), 2);
}

#[test]
fn open_file_replaces_when_disabled() {
    let d = temp_dir("open_single");
    let f1 = d.0.join("a.txt");
    fs::write(&f1, "x\ny\nz").unwrap();
    let mut ed = test_ed("seed");
    press(&mut ed, KeyCode::F(8), Mods::NONE);
    press_text(&mut ed, &f1.display().to_string());
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(ed.buffers.len(), 1);
    assert_eq!(ed.cur, 0);
    assert_eq!(lines(&ed), vec!["x", "y", "z"]);
    assert_eq!(ed.bs().buf.name, Some(f1));
}

#[test]
fn open_file_keeps_a_buffer_with_unsaved_edits_when_disabled() {
    let d = temp_dir("open_single_modified");
    let f1 = d.0.join("a.txt");
    fs::write(&f1, "x\ny\nz").unwrap();
    let mut ed = test_ed("seed");
    press_text(&mut ed, "EDIT ");
    assert!(ed.bs().buf.modified);
    press(&mut ed, KeyCode::F(8), Mods::NONE);
    press_text(&mut ed, &f1.display().to_string());
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(ed.buffers.len(), 2, "the edited buffer was not replaced");
    assert_eq!(lines(&ed), vec!["x", "y", "z"]);
    assert!(ed.status_text().unwrap().contains("unsaved edits"));
    assert!(!ed.config.multibuffer, "the setting is unchanged");
    assert_eq!(
        ed.buffers[0].buf.row(0).iter().collect::<String>(),
        "EDIT seed"
    );
    let f2 = d.0.join("b.txt");
    fs::write(&f2, "b").unwrap();
    press(&mut ed, KeyCode::F(8), Mods::NONE);
    press_text(&mut ed, &f2.display().to_string());
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(ed.buffers.len(), 2);
    assert_eq!(lines(&ed), vec!["b"]);
}

#[test]
fn open_missing_file_flashes() {
    let mut ed = test_ed("seed");
    press(&mut ed, KeyCode::F(8), Mods::NONE);
    press_text(&mut ed, "/no/such/file/rano_open_test.txt");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    let st = ed.status_text().unwrap();
    assert!(st.contains("Error:"), "status: {st}");
    assert!(ed.prompt.is_some(), "the open prompt stays open on error");
    assert_eq!(lines(&ed), vec!["seed"]);
}

#[test]
fn switch_buffers_wrap() {
    let mut ed = test_ed("a");
    ed.buffers.push(BufferState::new(buf_with("b")));
    press(&mut ed, KeyCode::Char('>'), Mods::ALT);
    assert_eq!(ed.cur, 1);
    let st = ed.status_text().unwrap();
    assert!(st.contains("Buffer:"), "status: {st}");
    press(&mut ed, KeyCode::Char('>'), Mods::ALT);
    assert_eq!(ed.cur, 0, "wraps past the last");
    press(&mut ed, KeyCode::Char('<'), Mods::ALT);
    assert_eq!(ed.cur, 1, "wraps back past the first");
}

#[test]
fn per_buffer_state_isolated() {
    let mut ed = test_ed("a\nb");
    ed.buffers.push(BufferState::new(buf_with("x\ny")));
    ed.cur = 1;
    press(&mut ed, KeyCode::Down, Mods::NONE);
    press(&mut ed, KeyCode::Right, Mods::NONE);
    assert_eq!(ed.bs().cursor, Pos { row: 1, col: 1 });
    press(&mut ed, KeyCode::Char('>'), Mods::ALT);
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 0, col: 0 },
        "buffer 1 keeps its own cursor"
    );
    press(&mut ed, KeyCode::Char('<'), Mods::ALT);
    assert_eq!(
        ed.bs().cursor,
        Pos { row: 1, col: 1 },
        "buffer 2's cursor preserved across the switch"
    );
    press_text(&mut ed, "Z");
    press(&mut ed, KeyCode::Char('>'), Mods::ALT);
    press_text(&mut ed, "Q");
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["a", "b"], "buffer 1 undoes only its edit");
    press(&mut ed, KeyCode::Char('<'), Mods::ALT);
    press(&mut ed, KeyCode::Char('u'), Mods::ALT);
    assert_eq!(lines(&ed), vec!["x", "y"], "buffer 2 undoes only its edit");
}

#[test]
fn title_shows_index_when_multibuffer() {
    let mut ed = test_ed("a");
    ed.bs_mut().buf.name = Some(PathBuf::from("/tmp/a.txt"));
    assert_eq!(ed.title_text(), "/tmp/a.txt");
    let mut b2 = buf_with("b");
    b2.name = Some(PathBuf::from("/tmp/b.txt"));
    ed.buffers.push(BufferState::new(b2));
    assert_eq!(ed.title_text(), "[1/2] /tmp/a.txt");
    press(&mut ed, KeyCode::Char('>'), Mods::ALT);
    assert_eq!(ed.title_text(), "[2/2] /tmp/b.txt");
}

#[test]
fn quit_cycles_modified_buffers() {
    let mut ed = test_ed("a");
    ed.buffers.push(BufferState::new(buf_with("b")));
    ed.buffers[0].buf.modified = true;
    ed.buffers[1].buf.modified = true;
    press(&mut ed, KeyCode::Char('x'), Mods::CTRL);
    assert!(matches!(
        ed.prompt.as_ref().map(|p| p.kind),
        Some(PromptKind::ConfirmSave)
    ));
    assert_eq!(ed.cur, 0);
    press(&mut ed, KeyCode::Char('n'), Mods::NONE);
    assert!(!ed.buffers[0].buf.modified, "'n' discards this buffer");
    assert_eq!(ed.cur, 1, "next modified buffer becomes current");
    assert!(matches!(
        ed.prompt.as_ref().map(|p| p.kind),
        Some(PromptKind::ConfirmSave)
    ));
    assert!(!ed.quit);
    press(&mut ed, KeyCode::Char('n'), Mods::NONE);
    assert!(!ed.buffers[1].buf.modified);
    assert!(ed.quit, "all modified buffers dealt with → quit");
}

#[test]
fn try_quit_other_modified() {
    let mut ed = test_ed("a");
    ed.buffers.push(BufferState::new(buf_with("b")));
    ed.buffers[1].buf.modified = true;
    press(&mut ed, KeyCode::Char('x'), Mods::CTRL);
    assert_eq!(ed.cur, 1, "the modified buffer becomes current");
    assert!(matches!(
        ed.prompt.as_ref().map(|p| p.kind),
        Some(PromptKind::ConfirmSave)
    ));
    assert!(!ed.quit);
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert!(!ed.quit, "cancel abandons the quit");
    assert!(ed.prompt.is_none());
}

#[test]
fn quit_save_cycles_to_next_modified() {
    let d = temp_dir("quit_cycle_save");
    let f1 = d.0.join("a.txt");
    let f2 = d.0.join("b.txt");
    let mut ed = test_ed("a");
    ed.bs_mut().buf.name = Some(f1.clone());
    ed.bs_mut().buf.modified = true;
    let mut b2 = buf_with("b");
    b2.name = Some(f2.clone());
    b2.modified = true;
    ed.buffers.push(BufferState::new(b2));
    press(&mut ed, KeyCode::Char('x'), Mods::CTRL);
    press(&mut ed, KeyCode::Char('y'), Mods::NONE);
    assert!(f1.exists());
    assert!(!ed.buffers[0].buf.modified);
    assert_eq!(ed.cur, 1, "saved → next modified buffer prompted");
    assert!(matches!(
        ed.prompt.as_ref().map(|p| p.kind),
        Some(PromptKind::ConfirmSave)
    ));
    press(&mut ed, KeyCode::Char('y'), Mods::NONE);
    assert!(f2.exists());
    assert!(ed.quit, "last buffer saved → quit");
}

// ---------- buffers: close, CLI files, reuse by jumps ----------

fn named_buffers(names: &[&str]) -> Editor {
    let mut ed = test_ed("0");
    ed.config.multibuffer = true;
    ed.bs_mut().buf.name = Some(PathBuf::from(names[0]));
    for (i, n) in names.iter().enumerate().skip(1) {
        let mut b = buf_with(&i.to_string());
        b.name = Some(PathBuf::from(n));
        ed.buffers.push(BufferState::new(b));
    }
    ed
}

#[test]
fn close_buffer_removes_it_and_lands_on_the_next() {
    let mut ed = named_buffers(&["/tmp/rano_c0", "/tmp/rano_c1", "/tmp/rano_c2"]);
    ed.cur = 1;
    press(&mut ed, KeyCode::Char('w'), Mods::ALT);
    assert_eq!(ed.buffers.len(), 2);
    assert_eq!(ed.cur, 1);
    assert_eq!(
        lines(&ed),
        vec!["2"],
        "the following buffer takes its place"
    );
    press(&mut ed, KeyCode::Char('w'), Mods::ALT);
    assert_eq!(ed.cur, 0, "closing the last one lands on the new last");
    press(&mut ed, KeyCode::Char('w'), Mods::ALT);
    assert_eq!(ed.buffers.len(), 1, "the last buffer stays");
    assert!(ed.status_text().unwrap().contains("^X"));
}

#[test]
fn close_modified_buffer_asks_and_n_discards() {
    let mut ed = named_buffers(&["/tmp/rano_m0", "/tmp/rano_m1"]);
    ed.buffers[0].buf.modified = true;
    press(&mut ed, KeyCode::Char('w'), Mods::ALT);
    assert!(matches!(
        ed.prompt.as_ref().map(|p| p.kind),
        Some(PromptKind::ConfirmClose)
    ));
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert_eq!(ed.buffers.len(), 2, "cancel keeps it");
    press(&mut ed, KeyCode::Char('w'), Mods::ALT);
    press(&mut ed, KeyCode::Char('n'), Mods::NONE);
    assert_eq!(ed.buffers.len(), 1);
    assert_eq!(lines(&ed), vec!["1"]);
}

/// Enter is not an answer to the prompts that read a single key. Five of them stay up
/// and change nothing; the ask reads it as `n` (see `replace_ask_enter_skips_the_match`).
/// `handle_prompt_key`'s two tables spell that out one variant at a time, and this is
/// what each of them says.
#[test]
fn enter_answers_none_of_the_key_answered_prompts() {
    // ConfirmSave, from ^X on a modified buffer.
    let mut ed = test_ed("one");
    ed.bs_mut().buf.modified = true;
    press(&mut ed, KeyCode::Char('x'), Mods::CTRL);
    assert_eq!(prompt_kind(&ed), Some(PromptKind::ConfirmSave));
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(
        prompt_kind(&ed),
        Some(PromptKind::ConfirmSave),
        "Enter kept the question up"
    );
    assert!(!ed.quit, "Enter did not quit");
    assert!(ed.bs().buf.modified, "Enter did not discard the changes");
    assert_eq!(lines(&ed), vec!["one"]);

    // ConfirmClose, from M-W on a modified buffer.
    let mut ed = test_ed("one");
    ed.buffers.push(BufferState::new(buf_with("two")));
    ed.bs_mut().buf.modified = true;
    press(&mut ed, KeyCode::Char('w'), Mods::ALT);
    assert_eq!(prompt_kind(&ed), Some(PromptKind::ConfirmClose));
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(prompt_kind(&ed), Some(PromptKind::ConfirmClose));
    assert_eq!(ed.buffers.len(), 2, "Enter did not close the buffer");
    assert!(ed.bs().buf.modified);

    // ConfirmOverwrite, from a write onto a file that is not this buffer's.
    let d = temp_dir("enter_overwrite");
    let f = d.0.join("there.txt");
    fs::write(&f, "old\n").unwrap();
    let mut ed = test_ed("new");
    ed.do_write(f.display().to_string());
    assert_eq!(prompt_kind(&ed), Some(PromptKind::ConfirmOverwrite));
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(prompt_kind(&ed), Some(PromptKind::ConfirmOverwrite));
    assert_eq!(
        fs::read_to_string(&f).unwrap(),
        "old\n",
        "Enter did not write"
    );
    assert_eq!(ed.pending_write.as_deref(), Some(f.as_path()));

    // ConfirmExternal, from a save of a file that changed on disk since it was read.
    let (_d, f, mut ed) = externally_changed("enter_ext");
    ed.save_to(f.clone());
    assert_eq!(prompt_kind(&ed), Some(PromptKind::ConfirmExternal));
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(prompt_kind(&ed), Some(PromptKind::ConfirmExternal));
    assert_eq!(
        fs::read_to_string(&f).unwrap(),
        "one\ntwo\nthree from elsewhere\n",
        "Enter did not overwrite"
    );
    assert!(ed.pending_write.is_some(), "the write is still waiting");

    // ConfirmMkdir, from a save whose directory is not there.
    let d = temp_dir("enter_mkdir");
    let deep = d.0.join("no/such/dir");
    let mut ed = test_ed("hello");
    ed.bs_mut().buf.modified = true;
    ed.do_write(deep.join("f.txt").display().to_string());
    assert_eq!(prompt_kind(&ed), Some(PromptKind::ConfirmMkdir));
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(prompt_kind(&ed), Some(PromptKind::ConfirmMkdir));
    assert!(!deep.exists(), "Enter made no directory");
    assert!(ed.pending_dir.is_some(), "the directory is still to make");
    assert!(ed.bs().buf.modified);

    // ReplaceAsk: the one of the six that Enter does answer, by skipping the match.
    let mut ed = test_ed("aa\naa");
    press(&mut ed, KeyCode::Char('4'), Mods::CTRL);
    press_text(&mut ed, "aa");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(prompt_kind(&ed), Some(PromptKind::ReplaceAsk));
    assert_eq!(ed.replace_pos, Some(Pos { row: 1, col: 0 }));
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert_eq!(prompt_kind(&ed), Some(PromptKind::ReplaceAsk));
    assert_eq!(
        ed.replace_pos,
        Some(Pos { row: 0, col: 0 }),
        "Enter skipped row 1"
    );
    assert_eq!(lines(&ed), vec!["aa", "aa"], "Enter replaced nothing");
}

#[test]
fn close_modified_buffer_y_saves_then_closes() {
    let d = temp_dir("close_save");
    let f = d.0.join("a.txt");
    let mut ed = named_buffers(&[f.to_str().unwrap(), "/tmp/rano_cs1"]);
    ed.buffers[0].buf.modified = true;
    press(&mut ed, KeyCode::Char('w'), Mods::ALT);
    press(&mut ed, KeyCode::Char('y'), Mods::NONE);
    assert_eq!(fs::read_to_string(&f).unwrap().trim_end(), "0");
    assert_eq!(ed.buffers.len(), 1);
    assert!(!ed.close_after_save);
}

#[test]
fn cancelling_the_file_name_of_a_close_forgets_the_close() {
    let mut ed = test_ed("scratch");
    ed.buffers.push(BufferState::new(buf_with("other")));
    ed.bs_mut().buf.modified = true;
    press(&mut ed, KeyCode::Char('w'), Mods::ALT);
    press(&mut ed, KeyCode::Char('y'), Mods::NONE);
    assert!(matches!(
        ed.prompt.as_ref().map(|p| p.kind),
        Some(PromptKind::WriteName)
    ));
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    assert!(!ed.close_after_save, "a later ^O must not close the buffer");
    assert_eq!(ed.buffers.len(), 2);
}

#[test]
fn closing_a_buffer_fixes_the_jump_back_stack() {
    let mut ed = named_buffers(&["/tmp/rano_j0", "/tmp/rano_j1", "/tmp/rano_j2"]);
    ed.def_back.push(DefBack {
        buf: None,
        idx: Some(1),
        pos: Pos { row: 0, col: 0 },
    });
    ed.def_back.push(DefBack {
        buf: None,
        idx: Some(2),
        pos: Pos { row: 0, col: 1 },
    });
    ed.cur = 1;
    press(&mut ed, KeyCode::Char('w'), Mods::ALT);
    assert_eq!(
        ed.def_back.len(),
        1,
        "entries into the closed buffer are gone"
    );
    assert_eq!(ed.def_back[0].idx, Some(1), "later indices shift down");
    ed.cur = 0;
    press(&mut ed, KeyCode::Char(','), Mods::ALT);
    assert_eq!(lines(&ed), vec!["2"]);
}

#[test]
fn extra_files_are_named_now_and_read_when_visited() {
    let d = temp_dir("deferred");
    let b = d.0.join("b.txt");
    fs::write(&b, "bee\n").unwrap();
    let missing = d.0.join("new.txt");
    let mut ed = test_ed("a");
    ed.bs_mut().buf.name = Some(d.0.join("a.txt"));
    ed.add_deferred_buffers(&[b.clone(), missing.clone(), b.clone()]);
    assert_eq!(ed.buffers.len(), 3, "a file named twice gets one buffer");
    assert_eq!(ed.buffers[1].pending_load.as_ref(), Some(&b));
    assert!(
        ed.buffers[2].pending_load.is_none(),
        "a new file has nothing to read"
    );
    assert!(!ed.start_pending_load(), "buffer 0 has nothing pending");
    press(&mut ed, KeyCode::Char('>'), Mods::ALT);
    assert!(ed.start_pending_load());
    assert!(ed.bs().pending_load.is_none());
    for _ in 0..200 {
        ed.load_poll();
        if !ed.loading() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(lines(&ed), vec!["bee"]);
}

#[test]
fn open_file_switches_to_an_already_open_buffer() {
    let d = temp_dir("open_dup");
    let f = d.0.join("a.txt");
    fs::write(&f, "disk").unwrap();
    let mut ed = named_buffers(&[f.to_str().unwrap(), "/tmp/rano_od1"]);
    ed.cur = 1;
    assert!(ed.open_file(f.to_str().unwrap()));
    assert_eq!(ed.buffers.len(), 2, "no second copy");
    assert_eq!(ed.cur, 0);
    assert_eq!(lines(&ed), vec!["0"], "the open buffer, not the disk text");
}

#[test]
fn definition_into_an_open_buffer_reuses_it() {
    let d = temp_dir("def_reuse");
    let src = d.0.join("src.rs");
    let tgt = d.0.join("tgt.rs");
    fs::write(&tgt, "fn t() {}\n").unwrap();
    let mut ed = named_buffers(&[src.to_str().unwrap(), tgt.to_str().unwrap()]);
    // An unsaved edit in the target buffer must be what the jump lands in.
    ed.buffers[1]
        .buf
        .set_rows(vec!["fn t() { edited }".chars().collect()]);
    let loc = lsp::DefLocation {
        uri: lsp::path_to_uri(&tgt),
        line: 0,
        character: 3,
    };
    ed.goto_location(loc, Pos { row: 0, col: 0 });
    assert_eq!(ed.buffers.len(), 2);
    assert_eq!(ed.cur, 1);
    assert_eq!(lines(&ed), vec!["fn t() { edited }"]);
    assert_eq!(ed.bs().cursor, Pos { row: 0, col: 3 });
    press(&mut ed, KeyCode::Char(','), Mods::ALT);
    assert_eq!(ed.cur, 0);
}

#[test]
fn definition_into_a_deferred_buffer_reads_it_first() {
    let d = temp_dir("def_deferred");
    let tgt = d.0.join("tgt.rs");
    fs::write(&tgt, "// one\n// two\nfn t() {}\n").unwrap();
    let mut ed = named_ed("fn a() {}\n", "/tmp/rano_def_deferred_src.rs");
    ed.config.multibuffer = true;
    ed.add_deferred_buffers(std::slice::from_ref(&tgt));
    let loc = lsp::DefLocation {
        uri: lsp::path_to_uri(&tgt),
        line: 2,
        character: 3,
    };
    ed.goto_location(loc, Pos { row: 0, col: 0 });
    assert_eq!(ed.cur, 1);
    assert!(ed.bs().pending_load.is_none());
    assert_eq!(ed.bs().cursor, Pos { row: 2, col: 3 });
    assert_eq!(lines(&ed).len(), 3);
}

#[test]
fn a_buffer_made_current_is_highlighted() {
    let dir = std::env::temp_dir().join("rano_hl_switch_fixture");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.rs");
    let b = dir.join("b.rs");
    std::fs::write(&a, "fn a() {}\n").unwrap();
    std::fs::write(&b, "fn b() {}\n").unwrap();
    let mut ed = test_ed("");
    ed.config.multibuffer = true;
    ed.text_h = 10;
    let colored = |ed: &Editor| ed.bs().hl.style_at(Pos { row: 0, col: 0 }).is_some();
    // F8 into a new buffer.
    assert!(ed.open_file(a.to_str().unwrap()));
    ed.ensure_highlight();
    assert!(colored(&ed), "F8 opened a.rs uncoloured");
    assert!(ed.open_file(b.to_str().unwrap()));
    ed.ensure_highlight();
    assert!(colored(&ed), "F8 opened b.rs uncoloured");
    // Back to a.rs through the buffer switch, after its grid was dropped.
    let ia = ed.find_buffer(&a).unwrap();
    ed.buffers[ia].hl = Default::default();
    ed.set_current(ia);
    ed.ensure_highlight();
    assert!(colored(&ed), "switching to a.rs left it uncoloured");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn open_prompt_shows_live_path_hints() {
    let dir = std::env::temp_dir().join("rano_hints_fixture");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("alpha.rs"), "").unwrap();
    std::fs::write(dir.join("beta.rs"), "").unwrap();
    let mut ed = test_ed("hidden text");
    let base = format!("{}/", dir.display());
    ed.prompt = Some(crate::prompt::Prompt {
        kind: PromptKind::OpenName,
        cursor: base.chars().count(),
        text: base.clone(),
    });
    assert!(ed.refresh_prompt_hints());
    assert!(!ed.refresh_prompt_hints());
    let buf = ui::Screen::of(&ed, 60, 12);
    let row = |y: u16| -> String { (0..60).map(|x| buf[(x, y)].symbol.clone()).collect() };
    // status row is 12 - 3 = 9; the hints sit on the row above it.
    assert!(row(8).contains("alpha.rs  beta.rs  sub/"), "{}", row(8));
    // Typing narrows them.
    ed.prompt.as_mut().unwrap().text = format!("{base}b");
    assert!(ed.refresh_prompt_hints());
    assert_eq!(
        ed.prompt_hints.as_ref().unwrap().2,
        vec!["beta.rs".to_string()]
    );
    ed.prompt = None;
    assert!(ed.refresh_prompt_hints());
    assert!(ed.prompt_hints.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hint_rows_cap_and_count_the_rest() {
    let names: Vec<String> = (0..20).map(|i| format!("file{i:02}.rs")).collect();
    let rows = ui::hint_rows(&names, 30, 2);
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r.chars().count() == 30));
    assert!(rows[1].trim_end().ends_with("(+16)"), "{:?}", rows);
}

#[test]
fn picker_draws_over_the_text() {
    let mut ed = test_ed("hidden text");
    ed.bs_mut().buf.name = Some(PathBuf::from("/tmp/rano_draw_a"));
    let mut b = buf_with("x");
    b.name = Some(PathBuf::from("/tmp/rano_draw_b"));
    ed.buffers.push(BufferState::new(b));
    ed.open_buffer_list();
    let buf = ui::Screen::of(&ed, 60, 12);
    let row = |y: u16| -> String { (0..60).map(|x| buf[(x, y)].symbol.clone()).collect() };
    assert!(row(1).contains("Buffers (2)"), "{}", row(1));
    assert!(row(2).contains("rano_draw_a"), "{}", row(2));
    assert!(row(3).contains("rano_draw_b"), "{}", row(3));
    assert!(!(1..9).any(|y| row(y).contains("hidden text")));
}

// ---------- read-only mode ----------

/// Nothing in read-only mode changes the buffer, and it says why.
#[test]
fn read_only_refuses_every_way_to_change_the_buffer() {
    // Each of these records an undo step except `undo`/`redo`: a new mutation that
    // forgets the gate is a hole this test makes visible.
    for (label, act) in [
        ("insert_char", 0usize),
        ("newline", 1),
        ("backspace", 2),
        ("delete_at", 3),
        ("cut", 4),
        ("paste", 5),
        ("paste_text", 6),
        ("delete_char_cut", 7),
        ("undo", 8),
        ("redo", 9),
        ("justify", 10),
        ("sort", 11),
        ("read", 12),
        ("insert_str_plain", 13),
    ] {
        let mut ed = test_ed("alpha\nbeta\ngamma\n");
        ed.set_read_only(true);
        // Somewhere in the middle, so every action has something to do.
        ed.bs_mut().cursor = crate::buffer::Pos { row: 1, col: 2 };
        ed.bs_mut().mark = Some(crate::buffer::Pos { row: 0, col: 0 });
        let before = lines(&ed);
        match act {
            0 => ed.insert_char('X'),
            1 => ed.newline(),
            2 => ed.backspace(),
            3 => ed.delete_at(),
            4 => ed.cut(),
            5 => ed.paste(),
            6 => ed.paste_text("pasted"),
            7 => ed.delete_char_cut(),
            8 => ed.undo(),
            9 => ed.redo(),
            10 => ed.justify(),
            11 => ed.sort_lines(),
            12 => ed.do_read("some-file.txt".to_string()),
            _ => ed.paste_text("plain"),
        };
        assert_eq!(lines(&ed), before, "{label} changed the buffer");
        let said = ed.status_text().unwrap_or_default();
        assert!(
            said.contains("Read-only"),
            "{label} did not say why: {said:?}"
        );
    }
}

/// A save is refused and the file on disk is untouched: the point of refusing at
/// the keystroke.
#[test]
fn read_only_refuses_the_save_and_leaves_the_file_alone() {
    let d = temp_dir("ro_save");
    let path = d.0.join("log.txt");
    fs::write(&path, "one\ntwo\n").unwrap();
    let buf = Buffer::from_file(&path).unwrap();
    let mut ed = Editor::new(buf, config::Config::default());

    ed.set_read_only(true);
    ed.bs_mut().buf.modified = true;
    ed.save_to(path.clone());
    assert_eq!(fs::read(&path).unwrap(), b"one\ntwo\n", "the file changed");
    let said = ed.status_text().unwrap_or_default();
    assert!(said.contains("Read-only"), "no reason given: {said:?}");

    // `start_write` is refused too, so no name is even asked for.
    ed.start_write();
    assert!(
        ed.prompt.is_none(),
        "a write prompt opened in read-only mode"
    );

    // And turning it off restores both editing and saving.
    ed.set_read_only(false);
    ed.insert_char('!');
    assert!(lines(&ed)[0].starts_with('!'), "editing did not come back");
    ed.save_to(path.clone());
    assert_eq!(
        fs::read(&path).unwrap(),
        b"!one\ntwo\n".to_vec().as_slice().to_vec()
    );
}

/// Navigation and search are not editing, and must still work in a file you will
/// not change.
#[test]
fn read_only_still_moves_and_searches() {
    let mut ed = test_ed("alpha\nbeta\ngamma\n");
    ed.set_read_only(true);
    ed.bs_mut().cursor = crate::buffer::Pos { row: 0, col: 0 };
    ed.handle_key(KeyEvent::new(KeyCode::Down, Mods::NONE));
    assert_eq!(ed.bs().cursor.row, 1, "movement works");
    ed.bs_mut().cursor = crate::buffer::Pos { row: 2, col: 0 };
    assert_eq!(ed.bs().cursor.row, 2);
    // The mark is view state, not document state: it may be set.
    ed.toggle_mark();
    assert!(ed.bs().mark.is_some(), "a mark is not an edit");
    assert_eq!(lines(&ed), vec!["alpha", "beta", "gamma"]);
}

/// The title says the buffer cannot be written — what a reader must know before
/// typing.
#[test]
fn the_title_says_view_when_read_only() {
    let mut ed = test_ed("x\n");
    let t = ui::title_for_test(&mut ed, 80);
    assert!(!t.contains("VIEW"), "{t:?}");
    ed.set_read_only(true);
    let t = ui::title_for_test(&mut ed, 80);
    assert!(t.contains("VIEW"), "{t:?}");
    // And it sits beside the mark rather than replacing it.
    ed.toggle_mark();
    let t = ui::title_for_test(&mut ed, 80);
    assert!(t.contains("VIEW") && t.contains('M'), "{t:?}");
}

// ---------- tail mode (-f/--follow) ----------

/// Pump the loader until the file has arrived: the same bounded loop `run` makes,
/// because a test that waits forever hangs CI.
fn settle(ed: &mut Editor) {
    for _ in 0..500 {
        ed.load_poll();
        if !ed.loading() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    panic!("the load never finished");
}

/// A `.log` of `n` numbered lines, in its own scratch directory.
fn numbered_log(tag: &str, n: usize) -> (TempDir, PathBuf) {
    let d = temp_dir(tag);
    let path = d.0.join("big.log");
    let text: String = (1..=n).map(|i| format!("line {i}\n")).collect();
    fs::write(&path, text).unwrap();
    (d, path)
}

/// A tail opens at the end: the rows it shows are the file's last ones.
#[test]
fn a_tail_open_shows_the_end_of_the_file() {
    let n = crate::loader::TAIL_ROWS + 300;
    let (_d, path) = numbered_log("tail_end", n);
    let mut ed = test_ed("");
    ed.start_tail(&path).expect("tail open");
    settle(&mut ed);

    let rows = lines(&ed);
    assert_eq!(
        rows.len(),
        crate::loader::TAIL_ROWS,
        "a tail is the last few screens, not the {n}-line file"
    );
    assert_eq!(
        rows[0],
        format!("line {}", n - crate::loader::TAIL_ROWS + 1)
    );
    assert_eq!(rows[rows.len() - 1], format!("line {n}"));
}

/// The view lands at the bottom: the cursor is on the last row, so the scroll that
/// follows it leaves the end of the file at the foot of the screen.
#[test]
fn a_tail_lands_at_the_bottom() {
    let (_d, path) = numbered_log("tail_bottom", crate::loader::TAIL_ROWS + 300);
    let mut ed = test_ed("");
    ed.text_h = 24;
    ed.start_tail(&path).expect("tail open");
    settle(&mut ed);
    // `tick` is what runs the scroll, so ask for it the way the run loop does.
    ed.tick(Instant::now());

    let rows = lines(&ed);
    assert_eq!(ed.bs().cursor.row, rows.len() - 1, "not on the last row");
    assert_eq!(
        ed.bs().scroll,
        rows.len() - ed.text_h,
        "not scrolled to the end"
    );
}

/// A tail is a view of somebody else's file: read-only, refusal at the keystroke.
#[test]
fn a_tail_is_read_only() {
    let (_d, path) = numbered_log("tail_ro", crate::loader::TAIL_ROWS + 300);
    let mut ed = test_ed("");
    ed.start_tail(&path).expect("tail open");
    settle(&mut ed);
    assert!(ed.bs().read_only, "a tail opened editable");

    let before = lines(&ed);
    ed.bs_mut().cursor = Pos { row: 0, col: 0 };
    ed.insert_char('X');
    assert_eq!(lines(&ed), before, "typing changed a tail");
    let said = ed.status_text().unwrap_or_default();
    assert!(said.contains("Read-only"), "it did not say why: {said:?}");
}

/// A tail follows: a `-f` view shows the new lines as they arrive, in order.
#[test]
fn a_tail_follows_the_growth() {
    use std::io::Write as _;
    let (_d, path) = numbered_log("tail_follow", 5);
    let mut ed = test_ed("");
    ed.text_h = 24;
    ed.start_tail(&path).expect("tail open");
    settle(&mut ed);
    assert_eq!(lines(&ed).len(), 5);
    assert_eq!(ed.bs().cursor.row, 4, "it opened at the bottom");

    // Something else appends, a row at a time.
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("append");
    writeln!(f, "line 6").expect("write");
    f.flush().expect("flush");
    let deadline = Instant::now() + crate::timing::wait_budget(Duration::from_secs(5));
    while lines(&ed).len() < 6 {
        assert!(Instant::now() < deadline, "the growth never arrived");
        ed.load_poll();
        std::thread::sleep(Duration::from_millis(2));
    }
    // And the view came with it, because it was at the end.
    ed.tick(Instant::now());
    assert_eq!(ed.bs().cursor.row, 5, "the view did not follow the end");
    assert_eq!(lines(&ed).last().unwrap(), "line 6");

    // A burst arrives whole and in order.
    writeln!(f, "line 7").expect("write");
    writeln!(f, "line 8").expect("write");
    f.flush().expect("flush");
    let deadline = Instant::now() + crate::timing::wait_budget(Duration::from_secs(5));
    while lines(&ed).len() < 8 {
        assert!(Instant::now() < deadline, "the burst never arrived");
        ed.load_poll();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(lines(&ed).last().unwrap(), "line 8");
    assert_eq!(ed.bs().cursor.row, 7);
}

/// A follow does not yank a reader: growth must not pull a view that is not at the
/// end.
#[test]
fn a_follow_leaves_a_scrolled_away_view_alone() {
    use std::io::Write as _;
    let n = crate::loader::TAIL_ROWS + 1000; // more than a screen, so it can scroll
    let want = crate::loader::TAIL_ROWS + 1; // the tail, plus the one that arrives
    let (_d, path) = numbered_log("tail_follow_scroll", n);
    let mut ed = test_ed("");
    ed.text_h = 24;
    ed.start_tail(&path).expect("tail open");
    settle(&mut ed);
    ed.tick(Instant::now());
    assert_eq!(lines(&ed).len(), crate::loader::TAIL_ROWS);
    // The user scrolls back to read the top of the tail.
    {
        let bs = ed.bs_mut();
        bs.scroll = 0;
        bs.cursor = Pos { row: 0, col: 0 };
    }

    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("append");
    writeln!(f, "line {}", n + 1).expect("write");
    f.flush().expect("flush");
    let deadline = Instant::now() + crate::timing::wait_budget(Duration::from_secs(5));
    while lines(&ed).len() < want {
        assert!(Instant::now() < deadline, "the growth never arrived");
        ed.load_poll();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(lines(&ed).last().unwrap(), &format!("line {}", n + 1));
    assert_eq!(ed.bs().scroll, 0, "the view was yanked to the bottom");
    assert_eq!(ed.bs().cursor.row, 0, "the cursor was moved");
}

/// A plain open is not a tail: the whole file, editable, from row 1.
#[test]
fn a_plain_open_is_not_a_tail() {
    let n = crate::loader::TAIL_ROWS + 300;
    let (_d, path) = numbered_log("tail_none", n);
    let mut ed = test_ed("");
    ed.start_load(&path).expect("open");
    settle(&mut ed);

    assert!(!ed.bs().read_only);
    assert!(ed.bs().tail.is_none());
    let rows = lines(&ed);
    assert_eq!(rows.len(), n, "a plain open shows the whole file");
    assert_eq!(rows[0], "line 1");
}

/// Pump the line count the way the run loop does.
fn settle_count(ed: &mut Editor) {
    for _ in 0..1000 {
        ed.line_count_poll();
        if !ed.counting() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    panic!("the line count never finished");
}

/// A tail's rows are not the file's lines, and the editor says so: the count is
/// what turns the buffer's row 0 into the file's line 1001.
#[test]
fn a_tail_numbering_is_unknown_until_the_count_answers() {
    // 1200 rows: the tail is 1001..1200, and until the count lands there is no
    // number at all.
    let n = crate::loader::TAIL_ROWS + 1000;
    let (_d, path) = numbered_log("tail_count", n);
    let mut ed = test_ed("");
    ed.start_tail(&path).expect("tail open");
    settle(&mut ed);

    assert!(
        ed.bs().line_number(0).is_none(),
        "a line number before anything counted it"
    );
    assert!(ed.counting(), "no count was started");
    let said = ed.counting_text().unwrap_or_default();
    assert!(said.contains("Counting lines"), "{said:?}");
    // A flash wins over the count: a refusal must never be hidden by a late number.
    ed.flash("something happened");
    assert_eq!(ed.status_text().as_deref(), Some("something happened"));

    settle_count(&mut ed);
    assert_eq!(ed.bs().line_number(0), Some(1001));
    assert_eq!(
        ed.bs().line_number(crate::loader::TAIL_ROWS - 1),
        Some(n as u64)
    );
    assert!(!ed.counting(), "the job outlived its answer");

    // An ordinary buffer names its own rows from 1.
    let ed = test_ed("a\nb\nc\n");
    assert_eq!(ed.bs().line_number(0), Some(1));
    assert_eq!(ed.bs().line_number(2), Some(3));
}

/// The gutter and the status line are blank while the count is in flight, and the
/// file's numbers when it lands, the gutter's width included.
#[test]
fn the_gutter_and_the_status_line_wait_for_the_count() {
    let n = crate::loader::TAIL_ROWS + 1000; // 1200 rows → 4 digits
    let (_d, path) = numbered_log("tail_render", n);
    let mut ed = test_ed("");
    ed.show_line_numbers = true;
    ed.text_w = 100;
    ed.text_h = 24;
    ed.start_tail(&path).expect("tail open");
    settle(&mut ed);
    // Not `tick` first: `tick` adopts the count, and this is the frame before it.

    let (before_first, before_status) = {
        let screen = ui::Screen::of(&ed, 100, 30);
        let row = |y: u16| -> String { (0..100).map(|x| screen[(x, y)].symbol.clone()).collect() };
        (row(1), row(27))
    };
    assert!(
        before_first.starts_with("    line 1001"),
        "the gutter claimed a number: {before_first:?}"
    );
    assert!(
        before_status.contains("Ln ?"),
        "the status line claimed a number: {before_status:?}"
    );

    settle_count(&mut ed);
    // The tail lands at the bottom: put the view and the cursor on the first row.
    {
        let bs = ed.bs_mut();
        bs.scroll = 0;
        bs.cursor = Pos { row: 0, col: 0 };
    }
    let (after_first, after_status) = {
        let screen = ui::Screen::of(&ed, 100, 30);
        let row = |y: u16| -> String { (0..100).map(|x| screen[(x, y)].symbol.clone()).collect() };
        (row(1), row(27))
    };
    assert!(
        after_first.starts_with("1001 line 1001"),
        "the gutter is not the file's numbering, at the file's width: {after_first:?}"
    );
    assert!(
        after_status.contains("Ln 1001"),
        "the status line is not the file's numbering: {after_status:?}"
    );
}

/// `Editor::position` is the number the status row would show, for a host drawing its own:
/// 1-based, and the line absent in the one state the row says `Ln ?` in.
#[test]
fn the_position_is_the_status_rows_own_number() {
    let mut ed = test_ed("a\nbb\nccc\n");
    ed.bs_mut().cursor = Pos { row: 2, col: 1 };
    let p = ed.position();
    assert_eq!((p.line, p.column), (Some(3), 2), "line and column, 1-based");

    // A tail before its count: the row is known and the file's line is not, which is exactly
    // the frame the status row leaves blank.
    ed.bs_mut().lines_before = None;
    assert_eq!(ed.position().line, None);
    assert_eq!(ed.position().column, 2, "the column does not wait for it");
}

/// Rows past the settled boundary are never parsed, asserted on the parse window.
/// A `.rs` name: `syntax::detect` has no language for `.log`.
#[test]
fn a_tail_does_not_parse_rows_past_the_settled_boundary() {
    use std::io::Write as _;
    let d = temp_dir("tail_settled");
    let path = d.0.join("settled.rs");
    let text: String = (0..300).map(|i| format!("let x{i} = {i};\n")).collect();
    fs::write(&path, &text).unwrap();

    let mut ed = test_ed("");
    ed.text_h = 24;
    ed.show_line_numbers = true;
    ed.start_tail(&path).expect("tail open");
    settle(&mut ed);
    ed.tick(Instant::now());

    let settled = ed.bs().tail.expect("a tail").rows_at_open.expect("settled");
    assert_eq!(
        settled,
        crate::loader::TAIL_ROWS,
        "the tail read is the settled set"
    );
    let have = ed.bs().hl.styled_window().expect("a window");
    assert_eq!(
        have.rows.1,
        settled - 1,
        "the window reached past the boundary"
    );

    // Growth: the new row must not be parsed, nor dirty the highlight.
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("append");
    writeln!(f, "fn main() {{}}").expect("write");
    f.flush().expect("flush");
    let deadline = Instant::now() + crate::timing::wait_budget(Duration::from_secs(5));
    while lines(&ed).len() < settled + 1 {
        assert!(Instant::now() < deadline, "the growth never arrived");
        ed.load_poll();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        !ed.highlight_dirty,
        "an append to a settled tail asked for a re-highlight"
    );
    // Forced, so the assertion is about the window, not about a refresh not happening.
    ed.highlight_dirty = true;
    ed.tick(Instant::now());
    let have = ed.bs().hl.styled_window().expect("still a window");
    assert!(
        have.rows.1 < settled,
        "the parser was handed a row the file is still writing: {:?}",
        have.rows
    );
    assert!(
        ed.bs()
            .hl
            .style_at(Pos {
                row: settled,
                col: 0
            })
            .is_none(),
        "a row past the boundary came back styled"
    );

    // Idle ticks on a grown, settled tail must not re-parse. Counted, not timed.
    ed.highlight_dirty = true;
    ed.tick(Instant::now());
    let before = ed.bs().hl.parses;
    for _ in 0..30 {
        ed.tick(Instant::now());
    }
    assert_eq!(
        ed.bs().hl.parses,
        before,
        "a settled tail re-parsed on idle frames"
    );
}

/// A plain open is not clamped: every row may be styled, no file is still writing
/// it.
#[test]
fn a_plain_open_styles_past_what_a_tail_would_settle() {
    let d = temp_dir("tail_not_clamped");
    let path = d.0.join("plain.rs");
    let text: String = (0..300).map(|i| format!("let x{i} = {i};\n")).collect();
    fs::write(&path, &text).unwrap();

    let mut ed = test_ed("");
    ed.text_h = 24;
    ed.start_load(&path).expect("open");
    settle(&mut ed);
    ed.bs_mut().scroll = crate::loader::TAIL_ROWS;
    ed.tick(Instant::now());

    assert_eq!(ed.bs().settled_last_row(), usize::MAX);
    let have = ed.bs().hl.styled_window().expect("a window");
    assert!(
        have.rows.1 > crate::loader::TAIL_ROWS,
        "a plain buffer was clamped to a tail's boundary: {:?}",
        have.rows
    );
}

/// A plain open has nothing to wait for: row 1 is line 1 from the first frame.
#[test]
fn a_plain_open_is_numbered_from_the_first_frame() {
    let (_d, path) = numbered_log("tail_plain_numbering", 5);
    let mut ed = test_ed("");
    ed.show_line_numbers = true;
    ed.text_w = 100;
    ed.text_h = 24;
    ed.start_load(&path).expect("open");
    settle(&mut ed);
    ed.tick(Instant::now());
    let screen = ui::Screen::of(&ed, 100, 30);
    let row = |y: u16| -> String { (0..100).map(|x| screen[(x, y)].symbol.clone()).collect() };
    assert!(row(1).starts_with(" 1 line 1"), "{:?}", row(1));
    assert!(row(27).contains("Ln 1, Col 1"), "{:?}", row(27));
}

/// The status line must not claim a line count it does not know.
#[test]
fn the_tail_says_what_it_is_instead_of_a_line_count() {
    let (_d, path) = numbered_log("tail_status", crate::loader::TAIL_ROWS + 300);
    let mut ed = test_ed("");
    ed.start_tail(&path).expect("tail open");
    settle(&mut ed);
    let said = ed.status_text().unwrap_or_default();
    assert!(said.contains("Tailing"), "{said:?}");
    assert!(
        !said.contains("Read"),
        "it claimed a line count it does not have: {said:?}"
    );

    // And a plain open still says what it always said.
    let (_d2, path2) = numbered_log("tail_status_plain", 3);
    let mut ed = test_ed("");
    ed.start_load(&path2).expect("open");
    settle(&mut ed);
    assert_eq!(ed.status_text().as_deref(), Some("Read 3 lines"));
}

/// A file shorter than a tail is shown whole, and an empty one is still a buffer.
#[test]
fn a_tail_of_a_short_or_empty_file_is_whole() {
    let (_d, path) = numbered_log("tail_short", 3);
    let mut ed = test_ed("");
    ed.start_tail(&path).expect("tail open");
    settle(&mut ed);
    assert_eq!(lines(&ed), vec!["line 1", "line 2", "line 3"]);
    assert!(ed.bs().tail.is_some(), "still a tail, just a short one");

    let d = temp_dir("tail_empty");
    let empty = d.0.join("empty.log");
    fs::write(&empty, "").unwrap();
    let mut ed = test_ed("");
    ed.start_tail(&empty).expect("tail open");
    settle(&mut ed);
    assert_eq!(lines(&ed), vec![""], "an empty tail is one empty row");
}

/// A file with no row boundary inside the tail window is refused rather than opened: the
/// alternative is reading the whole of it to show one row nobody can scroll.
#[test]
fn a_tail_with_no_row_boundary_in_the_window_is_refused() {
    let d = temp_dir("tail_no_boundary");
    let path = d.0.join("flat.log");
    let size = 2 * crate::loader::TAIL_WINDOW_MAX as usize;
    fs::write(&path, vec![b'x'; size]).unwrap();
    let mut ed = test_ed("");
    let err = ed
        .start_tail(&path)
        .expect_err("a newline-free file opened as a tail");
    assert!(
        err.to_string().contains("no row boundary"),
        "the open said {err}"
    );
    assert!(ed.bs().tail.is_none(), "a refused tail took the buffer");
    assert_eq!(lines(&ed), vec![""], "a refused tail wrote the buffer");
}

/// A tail keeps its own buffer's state: opening a second file plainly must not
/// leave the tail flag on it.
#[test]
fn a_plain_open_clears_the_tail_flag() {
    let (_d, path) = numbered_log("tail_clear", 5);
    let (_d2, other) = numbered_log("tail_clear2", 5);
    let mut ed = test_ed("");
    ed.start_tail(&path).expect("tail open");
    settle(&mut ed);
    assert!(ed.bs().tail.is_some());

    ed.start_load(&other).expect("open");
    settle(&mut ed);
    assert!(
        ed.bs().tail.is_none(),
        "a plain load inherited the tail flag"
    );
    assert!(
        !ed.bs().read_only,
        "read-only is per open, and this open did not ask for it"
    );
}

// ---------- a `.log` opens in log mode ----------

/// The rule is the name and nothing else: not a directory, not a content sniff.
#[test]
fn the_log_rule_is_the_name_and_nothing_else() {
    let ed = test_ed("");
    for (path, want) in [
        ("server.log", true),
        ("/var/log/syslog.log", true),
        ("/home/x/Projects/thing/out/serve.LOG", true),
        ("a.b.log", true),
        ("x.LoG", true),
        // Rotated logs are not `.log`: the extension is the whole rule.
        ("server.log.1", false),
        ("server.log.gz", false),
        ("log", false),
        ("logs", false),
        ("log.txt", false),
        ("src/log.rs", false),
        // A dotfile called `.log` is a dotfile, not a log.
        (".log", false),
        ("/", false),
    ] {
        assert_eq!(
            ed.log_mode_for(std::path::Path::new(path)),
            want,
            "{path:?} should {} be log mode",
            if want { "" } else { "not" }
        );
    }
    // And `--edit` turns every one of them off.
    let mut ed = test_ed("");
    ed.edit_override = true;
    assert!(!ed.log_mode_for(std::path::Path::new("server.log")));
}

/// One decision for every door: a `.log` tails, a `.rs` does not, and `--edit`
/// overrides.
#[test]
fn the_name_decides_as_a_log_or_as_a_file() {
    let d = temp_dir("log_named");
    let log = d.0.join("app.log");
    let rs = d.0.join("app.rs");
    let text: String = (1..=500).map(|i| format!("line {i}\n")).collect();
    fs::write(&log, &text).unwrap();
    fs::write(&rs, &text).unwrap();

    let mut ed = test_ed("");
    ed.start_named(&log).expect("open the log");
    settle(&mut ed);
    assert!(ed.bs().tail.is_some(), "a .log did not open as a tail");
    assert!(ed.bs().read_only, "a tail is a view (§20.6)");
    assert_eq!(lines(&ed).len(), crate::loader::TAIL_ROWS);
    assert_eq!(lines(&ed)[0], "line 301", "not the end of the file");

    let mut ed = test_ed("");
    ed.start_named(&rs).expect("open the source");
    settle(&mut ed);
    assert!(ed.bs().tail.is_none(), "a .rs opened as a tail");
    assert!(!ed.bs().read_only);
    assert_eq!(lines(&ed).len(), 500, "a plain open reads the whole file");

    // `--edit`: the same file, as a file.
    let mut ed = test_ed("");
    ed.edit_override = true;
    ed.start_named(&log).expect("open the log as a file");
    settle(&mut ed);
    assert!(ed.bs().tail.is_none());
    assert!(!ed.bs().read_only);
    assert_eq!(lines(&ed).len(), 500);
}

/// A `.log` opened later is not read eagerly either: `open_file` reads a file
/// whole, so a log is named and deferred instead.
#[test]
fn a_log_opened_later_is_deferred_and_then_opens_as_a_tail() {
    let d = temp_dir("log_open_file");
    let log = d.0.join("server.log");
    let rs = d.0.join("server.rs");
    let text: String = (1..=500).map(|i| format!("line {i}\n")).collect();
    fs::write(&log, &text).unwrap();
    fs::write(&rs, &text).unwrap();

    let mut ed = test_ed("");
    ed.text_h = 24;
    assert!(ed.open_file(log.to_str().unwrap()));
    assert!(
        ed.bs().pending_load.is_some(),
        "a .log was read eagerly by open_file"
    );
    assert_eq!(lines(&ed), vec![""], "nothing was read yet");
    ed.start_pending_load();
    settle(&mut ed);
    assert!(ed.bs().tail.is_some(), "it did not open as a tail");
    assert!(ed.bs().read_only);
    assert_eq!(lines(&ed)[0], "line 301");

    // The control: an ordinary file is still read here.
    let mut ed = test_ed("");
    assert!(ed.open_file(rs.to_str().unwrap()));
    assert!(ed.bs().pending_load.is_none());
    assert_eq!(lines(&ed).len(), 500, "a .rs is read on the spot");
}

// ---------- the mode, chosen rather than detected ----------

/// A chosen mode is used as it is, even where detection disagrees.
#[test]
fn a_chosen_mode_overrules_detection() {
    let d = temp_dir("mode_pick");
    let p = d.0.join("notes.txt");
    // No `=` and no `[section]`: the ladder must say nothing about this file.
    fs::write(&p, "fn main() { return 1; }\n").unwrap();
    let mut ed = test_ed("");
    ed.text_w = 80;
    ed.text_h = 24;
    ed.start_load(&p).expect("open");
    settle(&mut ed);
    ed.tick(Instant::now());
    // `.txt` detects as nothing, so nothing is coloured yet.
    let before = ed.bs().hl.style_at(Pos { row: 0, col: 0 });
    assert!(
        before.is_none() || before == Some(Style::new()),
        "{before:?}"
    );
    assert_eq!(ed.mode_name(), "plain", "a .txt is not a language");

    ed.do_setmode("rust");
    assert_eq!(
        ed.bs().hl.mode,
        crate::syntax::Mode::Lang(crate::syntax::Lang::Rust)
    );
    assert_eq!(ed.mode_name(), "rust");
    ed.tick(Instant::now());
    let after = ed.bs().hl.style_at(Pos { row: 0, col: 0 });
    assert!(
        after.is_some() && after != Some(Style::new()),
        "choosing rust coloured nothing: {after:?}"
    );
}

/// `plain` stops the guessing; `auto` puts the ladder back.
#[test]
fn plain_stops_the_guessing_and_auto_puts_it_back() {
    let mut ed = named_ed("fn main() {}\n", "/tmp/rano_mode_auto.rs");
    assert_eq!(ed.mode_name(), "rust", "detected from the name");
    ed.do_setmode("plain");
    assert_eq!(ed.bs().hl.mode, crate::syntax::Mode::Plain);
    assert_eq!(ed.mode_name(), "plain");
    ed.do_setmode("auto");
    assert_eq!(ed.bs().hl.mode, crate::syntax::Mode::Detected);
    assert_eq!(ed.mode_name(), "rust", "the ladder is back");
}

/// The prompt opens on the mode in effect, and an unknown name says so and changes
/// nothing.
#[test]
fn the_mode_prompt_opens_on_what_is_in_effect() {
    let mut ed = named_ed("fn main() {}\n", "/tmp/rano_mode_open.rs");
    ed.start_setmode();
    let p = ed.prompt.as_ref().expect("a prompt");
    assert_eq!(p.kind, PromptKind::SetMode);
    assert_eq!(p.text, "rust", "opens on the mode in effect");
    assert_eq!(p.cursor, 4, "with the cursor at its end");

    ed.do_setmode("nonsense");
    assert_eq!(
        ed.bs().hl.mode,
        crate::syntax::Mode::Detected,
        "an unknown name changed the mode"
    );
    let said = ed.status_text().unwrap_or_default();
    assert!(said.contains("No mode called"), "{said:?}");

    // A columnar format is a mode by its own name.
    ed.do_setmode("fstab");
    assert_eq!(
        ed.bs().hl.mode,
        crate::syntax::Mode::Lang(crate::syntax::Lang::Columns(
            crate::syntax::columns::Format::Fstab
        ))
    );
    assert_eq!(ed.mode_name(), "fstab");
}

/// A binary is not text: not read into rows, not highlighted, read-only.
#[test]
fn a_binary_opens_read_only_and_unread() {
    let d = temp_dir("binary_open");
    let p = d.0.join("thing.pyc");
    // A NUL in the first bytes: git's test, and the cheapest decisive one there is.
    fs::write(&p, b"\x0d\x0d\x0a\x00 not text at all \x00").unwrap();
    let mut ed = test_ed("");
    ed.text_w = 80;
    ed.text_h = 24;
    ed.start_load(&p).expect("open");
    settle(&mut ed);
    assert!(ed.bs().buf.binary, "the byte mark was not seen");
    assert!(ed.bs().read_only, "a binary is a view");
    assert_eq!(lines(&ed).len(), 1, "nothing was read into rows");
    assert!(!ed.loading(), "the loader is still running");

    // Refused at the keystroke, not at the save: there is no correct save to make.
    let before = ed.bs().buf.text();
    press(&mut ed, KeyCode::Char('x'), Mods::NONE);
    assert_eq!(ed.bs().buf.text(), before, "a binary accepted a keystroke");

    // And no grammar: nothing describes decoded noise.
    ed.tick(Instant::now());
    assert_eq!(ed.mode_name(), "plain", "a binary was given a language");
}

/// A builtin claims the file nobody configured it for; the door is asserted, not
/// the rendering, since a machine may have no `pdftoppm`.
#[test]
fn a_shipped_builtin_claims_a_pdf_from_the_command_line() {
    let d = temp_dir("builtin_pdf");
    let scripts = d.0.join("scripts");
    let pdf = d.0.join("paper.pdf");
    // A minimal one-page PDF: enough for the provider to claim, and nothing for it to render.
    fs::write(
        &pdf,
        b"%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n\
          3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]>>endobj\ntrailer<</Root 1 0 R>>\n%%EOF\n",
    )
    .unwrap();
    let mut ed = test_ed("");
    ed.load_builtins_from(&scripts);
    assert!(
        !ed.builtins.is_empty(),
        "the shipped builtins did not load from {}",
        scripts.display()
    );
    // The binary mark is what a PDF hits without a provider: NUL bytes in its first 8 KiB.
    ed.open_file(&pdf.to_string_lossy());
    assert_eq!(
        ed.bs().buf.name.as_deref(),
        Some(pdf.as_path()),
        "the provider did not claim the pdf"
    );
    assert!(ed.bs().read_only, "a provider's view is read-only");
    assert!(
        !ed.bs().buf.binary,
        "a claimed file is not the binary fallback"
    );
}

/// A `.wasm` dropped in `scripts/` is loaded, in name order. Startup read only `builtin::ALL`
/// and the config's one `plugin`, so a hand-installed script sat in the folder doing nothing.
#[test]
fn a_script_in_the_scripts_folder_loads_in_name_order() {
    let d = temp_dir("scripts_load");
    let scripts = d.0.join("scripts");
    fs::create_dir_all(&scripts).unwrap();
    // The manual's own bytes are the valid module at hand: two copies are two plugins.
    for name in ["b_second.wasm", "a_first.wasm"] {
        fs::write(scripts.join(name), crate::builtin::MANUAL.wasm).unwrap();
    }
    // Not scripts: the builtins' own folder, a directory wearing the extension, a text file.
    fs::create_dir_all(scripts.join("built-in")).unwrap();
    fs::create_dir_all(scripts.join("looks_like_a_script.wasm")).unwrap();
    fs::write(scripts.join("notes.txt"), b"not a plugin\n").unwrap();

    let mut ed = test_ed("");
    ed.load_scripts_from(&scripts);
    let got: Vec<String> = ed
        .builtins
        .iter()
        .map(|p| p.path().file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(got, vec!["a_first.wasm", "b_second.wasm"]);

    // A script that will not compile is named and skipped, and the good ones still load.
    fs::write(scripts.join("c_broken.wasm"), b"not wasm at all").unwrap();
    let mut ed = test_ed("");
    ed.load_scripts_from(&scripts);
    assert_eq!(
        ed.builtins.len(),
        2,
        "a broken script took a good one with it"
    );
    let note = ed.plugin_note.clone().unwrap_or_default();
    assert!(
        note.contains("c_broken.wasm"),
        "the broken script was not named: {note}"
    );
}

/// M-P on a provider's answer asks the text, not only the name: a rendered PDF is
/// `spec.pdf` and opens with `# title`, which the ladder calls nothing.
#[test]
fn a_rendered_document_toggles_in_and_out_of_prose() {
    let d = temp_dir("pdf_toggle");
    let p = d.0.join("spec.pdf");
    let md = "# spec.pdf\n\n## Page 1\n\nprose, and a fence:\n\n```text\nlaid out\n```\n";
    // The provider's answer is the buffer; the view is drawn over the text.
    let mut ed = test_ed(md);
    ed.text_w = 80;
    ed.text_h = 24;
    ed.bs_mut().buf.name = Some(p);
    ed.preview_answered(md);
    assert!(ed.diff_view.is_some(), "the prose view is up");
    // Out through the view's own door, and back in through M-P.
    ed.close_view();
    assert!(ed.diff_view.is_none(), "the view closed");
    ed.toggle_rendered_view();
    assert!(
        ed.diff_view.is_some(),
        "M-P did not come back: {}",
        ed.status
            .as_ref()
            .map(|s| s.text.clone())
            .unwrap_or_default()
    );
}

/// A view is not a place with no way out: `C-x` must work inside a preview.
#[test]
fn the_exit_key_reaches_inside_a_view() {
    let md = "# title\n\n## Page 1\n\nprose\n";
    let mut ed = test_ed(md);
    ed.text_w = 80;
    ed.text_h = 24;
    ed.preview_answered(md);
    assert!(ed.diff_view.is_some(), "a view is up");

    press(&mut ed, KeyCode::Char('x'), Mods::CTRL);
    assert!(
        ed.wants_quit(),
        "C-x does nothing inside a view: {}",
        ed.status
            .as_ref()
            .map(|s| s.text.clone())
            .unwrap_or_default()
    );
}

/// nano's recovery: a modified buffer goes to name.save in its own encoding, a second recovery
/// never overwrites the first, and an unmodified buffer or an internal view is not written.
#[test]
fn the_recovery_write_names_and_keeps_every_version() {
    let dir = temp_dir("recovery");
    let file = dir.0.join("note.txt");
    fs::write(&file, "base\n").unwrap();
    let mut ed = test_ed("base\nRECOVERYZZZ");
    ed.bs_mut().buf.name = Some(file.clone());
    ed.bs_mut().buf.modified = true;
    let written = ed.save_recovery();
    let save = dir.0.join("note.txt.save");
    assert_eq!(written, vec![save.clone()]);
    let text = fs::read_to_string(&save).unwrap();
    assert!(
        text.starts_with("base\nRECOVERYZZZ"),
        "the buffer's own text, not the file's: {text:?}"
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "base\n",
        "the original is untouched: a recovery is not a save"
    );
    // A second crash does not overwrite the first recovery: name.save.1.
    let written = ed.save_recovery();
    assert_eq!(written, vec![dir.0.join("note.txt.save.1")]);
    // An internal view has no file to recover to.
    ed.bs_mut().buf.name = Some(PathBuf::from("rano:manual"));
    assert!(ed.save_recovery().is_empty(), "an internal view is skipped");
    // And an unmodified buffer is not written again.
    ed.bs_mut().buf.name = Some(file.clone());
    ed.bs_mut().buf.modified = false;
    assert!(
        ed.save_recovery().is_empty(),
        "clean means nothing to recover"
    );
}

/// C-r in a preview reads the file it shows again and redraws it: the file changed on disk
/// after the preview opened, and both the view and the buffer follow rather than showing
/// stale prose.
#[test]
fn a_preview_rereads_the_file_it_shows() {
    let dir = temp_dir("reload");
    let file = dir.0.join("doc.md");
    fs::write(&file, "# First\n\nold words\n").unwrap();
    let mut ed = test_ed("# First\n\nold words\n");
    ed.bs_mut().buf.name = Some(file.clone());
    ed.toggle_rendered_view();
    let shown = |ed: &Editor| -> String {
        let v = ed.diff_view.as_ref().expect("a view");
        (0..40)
            .map(|i| v.line_text(i))
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(
        shown(&ed).contains("old words"),
        "the preview drew the file: {}",
        shown(&ed)
    );
    // The file changes out from under the preview — the usual reason to reread.
    fs::write(&file, "# Second\n\nnew words\n").unwrap();
    ed.reload_view();
    assert!(
        shown(&ed).contains("new words"),
        "the reread file is drawn: {}",
        shown(&ed)
    );
    assert!(
        !shown(&ed).contains("old words"),
        "and the stale prose is gone: {}",
        shown(&ed)
    );
    assert!(
        ed.bs().buf.text().contains("new words"),
        "the buffer followed the file: {}",
        ed.bs().buf.text()
    );
}

/// C-r reloads through the editor's own reader, not a UTF-8-only read: a windows-1252
/// file that opened decodes again on the reread instead of erroring as invalid UTF-8.
#[test]
fn a_preview_rereads_a_non_utf8_file_through_the_editors_reader() {
    let dir = temp_dir("reload_l1");
    let file = dir.0.join("doc.md");
    // `caf\xe9` — café in windows-1252, invalid as UTF-8.
    fs::write(&file, b"# Caf\xe9\n").unwrap();
    let mut ed = test_ed("");
    ed.bs_mut().buf = crate::buffer::Buffer::from_file(&file).unwrap();
    ed.toggle_rendered_view();
    assert!(
        ed.diff_view.is_some(),
        "the preview opened the latin-1 file"
    );
    fs::write(&file, b"# Th\xe9\n").unwrap();
    ed.reload_view();
    let v = ed.diff_view.as_ref().expect("the view survived the reread");
    let shown: String = (0..40)
        .map(|i| v.line_text(i))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        shown.contains("Thé"),
        "the reread latin-1 file decoded: {shown}"
    );
}

/// C-r refuses a buffer with unsaved edits, says so, and replaces nothing: this is the
/// one path where a reload could lose the operator's work. Implemented and reviewed
/// twice; pinned here because untested is unpinned.
#[test]
fn a_preview_reread_refuses_unsaved_edits() {
    let dir = temp_dir("reload_dirty");
    let file = dir.0.join("doc.md");
    fs::write(&file, "# On disk\n\nold words\n").unwrap();
    let mut ed = test_ed("# On disk\n\nold words\n");
    ed.bs_mut().buf.name = Some(file.clone());
    ed.toggle_rendered_view();
    // The operator edits the buffer after the preview opened.
    ed.bs_mut().buf.modified = true;
    // And the file changes on disk too — the tempting case.
    fs::write(&file, "# Changed\n\nnew words\n").unwrap();
    ed.reload_view();
    let flash = ed
        .status
        .as_ref()
        .map(|f| f.text.clone())
        .unwrap_or_default();
    assert!(
        flash.contains("unsaved edits"),
        "the refusal says why: {flash}"
    );
    assert!(
        ed.bs().buf.text().contains("old words"),
        "the buffer is untouched: {}",
        ed.bs().buf.text()
    );
    assert!(ed.diff_view.is_some(), "the view stays open");
    let v = ed.diff_view.as_ref().expect("the view");
    let shown: String = (0..20)
        .map(|i| v.line_text(i))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !shown.contains("new words"),
        "the reread file never reached the glass: {shown}"
    );
}

/// A wide pane centres a 100-column text column, and wrap, clicks and the cursor agree on it.
#[test]
fn a_wide_pane_centres_the_text_column() {
    let mut ed = test_ed("fn main() {\n    body();\n}\n");
    ed.set_area(crate::editor::Area::new(0, 0, 200, 20));
    // The TEXT grid is capped; `text_w` is that grid plus the gutter, which sits in the margin
    // left of it, so the text itself starts at column 50.
    let g = ed.gutter_w();
    assert_eq!(ed.text_w, 100 + g, "the text grid is capped");
    assert_eq!(
        ed.text_x as usize + g,
        50,
        "and the text starts at the centre"
    );
    // The draw puts the gutter at the column's left edge and the cursor inside it.
    let rect = crate::render::Rect::new(0, 0, 200, 20);
    let mut buf = crate::render::Buffer::empty(rect);
    let cursor = crate::ui::draw_in(&mut buf, rect, &ed).expect("a cursor");
    assert_eq!(
        cursor.0 as usize, 50,
        "the cursor is in the text grid's first column, after the gutter: {cursor:?}"
    );
    // A click in the left margin lands on column 0; inside the column it maps through the
    // gutter; and the same click in a narrow pane is a different column, because the pane is
    // the column there.
    ed.bs_mut().cursor = Pos { row: 0, col: 0 };
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 2, 5)));
    assert_eq!(ed.bs().cursor.col, 0, "the margin is column 0");
    // The column's text starts at 50 (gutter included), so four cells into the text is 50 + 3 + 4.
    let col = 50 + g + 4;
    assert!(ed.handle_mouse(me(MouseKind::Press(MouseButton::Left), 2, col as u16)));
    assert_eq!(
        ed.bs().cursor.col,
        4 + g,
        "four cells into the text, past the gutter"
    );
    // Nothing changes when nothing has to: a pane narrower than the cap keeps every column.
    let mut narrow = test_ed("x\n");
    narrow.set_area(crate::editor::Area::new(0, 0, 80, 20));
    assert_eq!(
        (narrow.text_w, narrow.text_x),
        (80, 0),
        "a pane at the cap keeps every column"
    );
    // And `text_width = 0` is "as wide as the pane".
    let mut full = test_ed("x\n");
    full.text_max = None;
    full.set_area(crate::editor::Area::new(0, 0, 200, 20));
    assert_eq!(
        (full.text_w, full.text_x),
        (200, 0),
        "text_width = 0 is as wide as the pane"
    );
}

/// Soft wrap is at the column's width, not the pane's.
#[test]
fn wrap_follows_the_centred_column() {
    let long = "x".repeat(180);
    let mut ed = test_ed(&format!("{long}\n"));
    ed.set_area(crate::editor::Area::new(0, 0, 200, 20));
    ed.wrap = true;
    ed.ensure_wrap_prefix();
    let total = ed.scroll_total(10);
    let g = ed.gutter_w();
    assert!(
        total >= (180 / (100 - g)).max(2),
        "180 columns wrapped at the column's {} fit in {total} rows",
        100 - g
    );
}

/// Edit and preview put the text in the same column at every pane width.
#[test]
fn edit_and_preview_agree_on_the_text_column() {
    let md = "# Title\n\n| ref | ASan | UBSan | total |\n|---|---:|---:|---:|\n| OrioleDB 16 / 17 / 18 | 97 / 101 / 116 | 175 / 190 / 196 | 875 |\n";
    for w in [40u16, 57, 80, 101, 105, 200, 241] {
        let mut ed = named_ed(md, "x.md");
        ed.set_area(crate::editor::Area::new(0, 0, w, 20));
        let rect = crate::render::Rect::new(0, 0, w, 20);
        // The first cell of a row that is not the gutter's, in each mode.
        let first = |buf: &crate::render::Buffer, y: u16, skip: usize| {
            (skip..w as usize).find(|x| {
                buf.cell(*x as u16, y)
                    .map(|c| !c.symbol.trim().is_empty())
                    .unwrap_or(false)
            })
        };
        let mut buf = crate::render::Buffer::empty(rect);
        crate::ui::draw_in(&mut buf, rect, &ed);
        let g = ed.gutter_w();
        // Past the gutter AND the margin: the gutter's own columns hold line numbers.
        let edit = first(&buf, 1, ed.text_x as usize + g).expect("the text is drawn");
        press(&mut ed, KeyCode::Char('p'), Mods::ALT);
        let mut buf = crate::render::Buffer::empty(rect);
        crate::ui::draw_in(&mut buf, rect, &ed);
        // The first row of the frame, wherever its rules start: that is the column a reader
        // compares with the text's.
        let preview = first(&buf, 1, 0).expect("the prose is drawn");
        assert_eq!(
            preview, edit,
            "at {w} columns the preview starts at {preview} and the text at {edit}"
        );
    }
}

/// **The file picker**: fuzzy and glob matching, folders first and always there, Tab selecting
/// through the list, and an empty Enter opening the folder itself.
#[test]
fn the_file_picker_matches_selects_and_opens() {
    let d = temp_dir("picker");
    std::fs::create_dir_all(d.0.join("src")).unwrap();
    for n in ["README.md", "notes.md", "main.rs", "Cargo.toml"] {
        fs::write(d.0.join(n), "x").unwrap();
    }
    let mut ed = test_ed("");
    ed.bs_mut().buf.name = Some(d.0.join("main.rs"));

    // Fuzzy: `<the folder>/md` finds the markdown files by subsequence, and the folders stay
    // for descending.
    press(&mut ed, KeyCode::F(8), Mods::NONE);
    let mut filter = format!("{}/", d.0.display());
    filter.push_str("md");
    for ch in filter.chars() {
        press(&mut ed, KeyCode::Char(ch), Mods::NONE);
    }
    ed.tick(std::time::Instant::now());
    let (_, _, entries, sel) = ed.path_hints.as_ref().expect("the pane");
    assert_eq!(*sel, 0);
    assert!(
        entries.iter().all(|e| e.name.ends_with(".md")),
        "everything on the list matched, folders included: {entries:?}"
    );
    assert!(
        !entries.iter().any(|e| e.name == "src/"),
        "src/ did not match `md`"
    );

    // Glob: `*.rs` finds the Rust files only (and the folders).
    let p = ed.prompt.take();
    let mut p = p.unwrap();
    p.text = format!("{}/", d.0.display());
    p.cursor = p.text.chars().count();
    for ch in "*.rs".chars() {
        p.text.push(ch);
        p.cursor += 1;
    }
    ed.prompt = Some(p);
    ed.tick(std::time::Instant::now());
    let names: Vec<String> = ed
        .path_hints
        .as_ref()
        .map(|(_, _, e, _)| e.iter().map(|h| h.name.clone()).collect())
        .unwrap_or_default();
    assert!(names.iter().any(|n| n == "main.rs"), "{names:?}");
    assert!(!names.iter().any(|n| n == "README.md"), "{names:?}");

    // Tab walks the list; Enter opens what it lands on.
    press(&mut ed, KeyCode::Tab, Mods::NONE); // completes to "" (nothing common): selects
    let target = ed
        .path_hints
        .as_ref()
        .and_then(|(_, _, e, sel)| e.get(*sel))
        .map(|h| h.name.clone())
        .unwrap_or_default();
    let dir_part = format!("{}/", d.0.display());
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert!(ed.bs().buf.name.is_some(), "something opened");
    assert_eq!(
        ed.bs().buf.name.as_deref().unwrap().display().to_string(),
        format!("{dir_part}{target}")
    );

    // An empty Enter opens the folder itself, as a listing: "open ." without typing it. The
    // prompt's Enter closes it first, so ask for a fresh one.
    press(&mut ed, KeyCode::F(8), Mods::NONE);
    assert_eq!(
        ed.prompt.as_ref().map(|p| p.kind),
        Some(PromptKind::OpenName),
        "the prompt is open"
    );
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    assert!(
        ed.bs().dir.is_some(),
        "the buffer's folder opened as a listing"
    );
    assert_eq!(ed.bs().buf.name.as_deref(), Some(d.0.as_path()));
}

/// **The picker's pane**: multiple columns, folders bold, the selected entry reversed - and on
/// the pane's own background, so the terminal's colour scheme shows through.
#[test]
fn the_picker_pane_paints_columns_and_the_selection() {
    let d = temp_dir("picker_pane");
    std::fs::create_dir_all(d.0.join("src")).unwrap();
    for n in ["README.md", "main.rs", "Cargo.toml"] {
        fs::write(d.0.join(n), "x").unwrap();
    }
    let mut ed = test_ed("");
    ed.bs_mut().buf.name = Some(d.0.join("main.rs"));
    ed.set_area(crate::editor::Area::new(0, 0, 100, 24));
    press(&mut ed, KeyCode::F(8), Mods::NONE);
    let mut filter = format!("{}/", d.0.display());
    filter.push_str("*.rs");
    for ch in filter.chars() {
        press(&mut ed, KeyCode::Char(ch), Mods::NONE);
    }
    ed.tick(std::time::Instant::now());
    press(&mut ed, KeyCode::Tab, Mods::NONE);
    // Draw and look: with `*.rs` the folder is gone too (it obeys the filter), so the pane is
    // main.rs alone, selected.
    let rect = crate::render::Rect::new(0, 0, 100, 24);
    let mut buf = crate::render::Buffer::empty(rect);
    crate::ui::draw_in(&mut buf, rect, &ed);
    let mut pane_row = None;
    for y in (0..24).rev() {
        let r: String = (0..100)
            .map(|x| buf.cell(x, y).map(|c| c.symbol.clone()).unwrap_or_default())
            .collect();
        if r.contains("main.rs") {
            pane_row = Some((y, r));
            break;
        }
    }
    let (y, row) = pane_row.expect("the pane row");
    assert!(
        !row.contains("src/"),
        "the folder obeyed the filter: {row:?}"
    );
    let sel_x = row.find("main.rs").expect("the file is placed");
    let sel_style = buf.cell(sel_x as u16, y).expect("a cell").style.clone();
    // `rev()` here is Role::Bar, which every theme renders as reversed video.
    assert_eq!(
        sel_style.top(),
        crate::style::Role::Bar,
        "the selected entry is reversed: {sel_style:?}"
    );
    // The folder's bold is checked on the EMPTY filter, where folders match by being folders:
    // one row above, a fresh F8 shows them first and strong.
    press(&mut ed, KeyCode::Esc, Mods::NONE);
    press(&mut ed, KeyCode::F(8), Mods::NONE);
    let mut filter = format!("{}/", d.0.display());
    filter.push('*');
    for ch in filter.chars() {
        press(&mut ed, KeyCode::Char(ch), Mods::NONE);
    }
    ed.tick(std::time::Instant::now());
    // Select past the folder, so the folder's own style (bold, not the selection's reverse)
    // is what the cell carries.
    press(&mut ed, KeyCode::Tab, Mods::NONE);
    press(&mut ed, KeyCode::Tab, Mods::NONE);
    let mut buf = crate::render::Buffer::empty(rect);
    crate::ui::draw_in(&mut buf, rect, &ed);
    let mut dir_row = None;
    for yy in (0..24).rev() {
        let r: String = (0..100)
            .map(|x| {
                buf.cell(x, yy)
                    .map(|c| c.symbol.clone())
                    .unwrap_or_default()
            })
            .collect();
        if r.contains("src/") {
            dir_row = Some((yy, r));
            break;
        }
    }
    let (dy, drow) = dir_row.expect("the folder is placed, matching *");
    let dx = drow.find("src/").expect("placed");
    let dir_style = buf.cell(dx as u16, dy).expect("a cell").style.clone();
    assert!(
        dir_style.top() == crate::style::Role::Strong,
        "the folder is bold: {dir_style:?}"
    );
    let y = dy;
    let sel_x = dx; // silence unused when the block above moved them
    // And the pane is not the reversed strip: its background is the theme's own.
    let plain = buf
        .cell((sel_x - 1) as u16, y)
        .expect("a cell")
        .style
        .clone();
    assert!(
        !plain.attrs.contains(crate::style::Attrs::REVERSE),
        "the separator is not reversed: {plain:?}"
    );
}

/// **Enter opens the Tab-selected entry with no directory typed**: the picker lists "." then,
/// so the entry's own name is the path - the case where the filter had no `/` and Enter used to
/// fall through to opening the literal filter.
#[test]
fn enter_opens_the_selected_entry_with_no_directory_typed() {
    let d = temp_dir("picker_nodir");
    for n in ["alpha.md", "beta.md", "gamma.rs"] {
        fs::write(d.0.join(n), "x").unwrap();
    }
    // The picker lists "." when no directory is typed, so the test stands in the temp folder
    // for the moment (restored on the way out; nothing else in the suite reads a relative path).
    struct BackIn(std::path::PathBuf);
    impl Drop for BackIn {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.0);
        }
    }
    let back = BackIn(std::env::current_dir().unwrap());
    std::env::set_current_dir(&d.0).unwrap();
    let mut ed = test_ed("x");
    ed.bs_mut().buf.name = Some(d.0.join("alpha.md"));
    press(&mut ed, KeyCode::F(8), Mods::NONE);
    for ch in "*.md".chars() {
        press(&mut ed, KeyCode::Char(ch), Mods::NONE);
    }
    ed.tick(std::time::Instant::now());
    // Two markdown files match; Tab completes nothing (nothing common past the filter) and
    // selects the second.
    press(&mut ed, KeyCode::Tab, Mods::NONE);
    let target = ed
        .path_hints
        .as_ref()
        .and_then(|(_, _, e, sel)| e.get(*sel))
        .map(|h| h.name.clone())
        .unwrap_or_default();
    assert_eq!(target, "beta.md", "the second of the two matches");
    press(&mut ed, KeyCode::Enter, Mods::NONE);
    // The path as built is the directory part ("" here) plus the entry's name, so it is
    // relative - correct, since "." is where the picker listed.
    assert_eq!(
        ed.bs().buf.name.as_deref(),
        Some(std::path::Path::new("beta.md")),
        "the selected file opened"
    );
    assert!(ed.prompt.is_none(), "the prompt closed");
    drop(back);
}
