//! Performance measurement, kept in the tree so the numbers are reproducible:
//! `cargo test --release --bin rano bench -- --ignored --nocapture`. Per file,
//! open (read + first highlight), one keystroke, and one frame.

use crate::buffer::Buffer;
use crate::config;
use crate::editor::Editor;
use crate::term::{KeyCode, KeyEvent, Mods};
use crate::ui;
use crate::width;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

struct Sample {
    label: String,
    path: PathBuf,
    bytes: u64,
    lines: usize,
    longest: usize,
}

fn sample(label: &str, path: &str) -> Option<Sample> {
    let p = Path::new(path);
    if !p.exists() {
        return None;
    }
    let bytes = std::fs::metadata(p).ok()?.len();
    let buf = Buffer::from_file(p).ok()?;
    let longest = buf.rows().map(Vec::len).max().unwrap_or(0);
    Some(Sample {
        label: label.to_string(),
        path: p.to_path_buf(),
        bytes,
        lines: buf.row_count(),
        longest,
    })
}

/// `n` iterations of `f`, reporting the median and p95 in microseconds.
fn time<F: FnMut()>(n: usize, mut f: F) -> (f64, f64) {
    // One warm run, untimed: the first call allocates the caches.
    f();
    let mut ns: Vec<u128> = Vec::with_capacity(n);
    for _ in 0..n {
        let t = Instant::now();
        f();
        ns.push(t.elapsed().as_nanos());
    }
    ns.sort_unstable();
    let med = ns[ns.len() / 2] as f64 / 1e3;
    let p95 = ns[(ns.len() * 95 / 100).min(ns.len() - 1)] as f64 / 1e3;
    (med, p95)
}

/// What one keystroke's didChange costs to build and write: the whole document, which is
/// what every send used to carry, against the span the edit named.
#[test]
#[ignore = "performance measurement; run explicitly with --ignored --nocapture"]
fn bench_lsp_change_cost() {
    use crate::lsp::DocSpan;

    const ROWS: usize = 1_000_000;
    let text: String = (0..ROWS)
        .map(|i| format!("line {i} of a file nobody typed by hand\n"))
        .collect();
    let mut e = Editor::new(
        Buffer::from_text(&text, None, crate::encoding::Encoding::Utf8),
        config::Config::default(),
    );
    let rows = e.bs().buf.row_count();
    assert_eq!(rows, ROWS, "the fixture");
    let (mut client, written, _def, _tx) = crate::lsp::test_client("file:///t.rs");
    client.opened_with(&text);
    e.bs_mut().lsp = Some(client);

    // One row edited in the middle: the span a keystroke leaves behind.
    let row = rows / 2;
    fn span_send(e: &mut Editor, rows: usize, row: usize) -> bool {
        let mut s = DocSpan::synced(rows);
        assert!(s.edit(row, 1, 1, rows), "the fixture's one-row edit");
        {
            let bs = e.bs_mut();
            bs.lsp_span = Some(s);
            bs.lsp_dirty = true;
        }
        e.lsp_push(Instant::now())
    }
    fn whole_send(e: &mut Editor) -> bool {
        {
            let bs = e.bs_mut();
            bs.lsp_span = None;
            bs.lsp_dirty = true;
        }
        e.lsp_push(Instant::now())
    }
    let (span_ns, whole_ns) = crate::timing::best_ratio(5, || {
        let t = Instant::now();
        assert!(span_send(&mut e, rows, row), "the span send went out");
        let span = t.elapsed().as_nanos();
        let t = Instant::now();
        assert!(whole_send(&mut e), "the whole-document send went out");
        let whole = t.elapsed().as_nanos();
        // The test sink holds every byte written; a few whole documents would be most of
        // the memory this measures through.
        written.lock().unwrap().clear();
        (span, whole)
    });

    // The text building alone, which is where the 24 ms was: `Buffer::text` walks every
    // row and allocates one document-sized string; the span copies the rows it covers.
    let (span_text_ns, whole_text_ns) = crate::timing::best_ratio(5, || {
        let t = Instant::now();
        let n = crate::lsp_ctrl::span_text(&e.bs().buf, row, row + 1).len();
        std::hint::black_box(n);
        let span = t.elapsed().as_nanos();
        let t = Instant::now();
        let n = e.bs().buf.text().len();
        std::hint::black_box(n);
        let whole = t.elapsed().as_nanos();
        (span, whole)
    });

    // A server that has stopped, with no span: what an undo or an unnamed edit leaves
    // behind, which is the ordinary state after rust-analyzer dies on a file this size.
    // Each flush must cost nothing, because the text it would send is never built.
    e.bs().lsp.as_ref().unwrap().died_for_test("gone");
    let dead_flush_ns = (0..20)
        .map(|i| {
            {
                let bs = e.bs_mut();
                bs.lsp_span = None;
                bs.lsp_dirty = true;
            }
            let t = Instant::now();
            e.lsp_flush(Instant::now() + std::time::Duration::from_millis(400 + i * 400));
            t.elapsed().as_nanos()
        })
        .min()
        .unwrap_or(0);

    let ratio = |a: u128, b: u128| a as f64 / (b as f64).max(f64::MIN_POSITIVE);
    println!(
        "\ndidChange, one row of {ROWS} changed: {} document, least of 5\n",
        human(text.len() as u64)
    );
    println!(
        "{:<28} {:>12} {:>12} {:>9}",
        "", "span", "whole", "whole/span"
    );
    println!("{}", "-".repeat(64));
    println!(
        "{:<28} {:>12} {:>12} {:>8.1}x",
        "build + write",
        ms(span_ns as f64 / 1000.0),
        ms(whole_ns as f64 / 1000.0),
        ratio(whole_ns, span_ns)
    );
    println!(
        "{:<28} {:>12} {:>12} {:>8.1}x",
        "the text alone",
        ms(span_text_ns as f64 / 1000.0),
        ms(whole_text_ns as f64 / 1000.0),
        ratio(whole_text_ns, span_text_ns)
    );
    println!(
        "\nflush on a stopped server with no span, least of 20: {}",
        ms(dead_flush_ns as f64 / 1000.0)
    );
    println!();
}

fn ms(us: f64) -> String {
    if us >= 10_000.0 {
        format!("{:>8.2} ms", us / 1000.0)
    } else if us >= 1000.0 {
        format!("{:>8.1} ms", us / 1000.0)
    } else {
        format!("{:>8.1} µs", us)
    }
}

fn human(n: u64) -> String {
    if n >= 1 << 30 {
        format!("{:.1} GiB", n as f64 / (1u64 << 30) as f64)
    } else if n >= 1 << 20 {
        format!("{:.1} MiB", n as f64 / (1u64 << 20) as f64)
    } else if n >= 1 << 10 {
        format!("{:.0} KiB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

/// The measured files: big in different ways. Synthetic ones live in
/// `/tmp/ranoperf`; the real ones are large text files on this machine.
fn samples() -> Vec<Sample> {
    let mut v = Vec::new();
    // One enormous line: the minified-JS shape, and the wrap/cursor stress.
    for (label, path) in [
        ("minified20.js (20MB 1 line)", "/tmp/ranoperf/minified20.js"),
        ("minified.js (1 line)", "/tmp/ranoperf/minified.js"),
        ("oneline.txt (1 line)", "/tmp/ranoperf/oneline.txt"),
        ("big.log (30 MB)", "/tmp/ranoperf/big.log"),
        ("huge200.log (193 MB)", "/tmp/ranoperf/huge200.log"),
        ("big.rs (7 MB)", "/tmp/ranoperf/big.rs"),
        ("big.md (3 MB)", "/tmp/ranoperf/big.md"),
        // Real files, if this machine still has them.
        (
            "leticl app.rs",
            "/home/dead/Projects/letibot/letibot/crates/tui/src/app.rs",
        ),
        (
            "ci README.md",
            "/home/dead/Projects/ci-tmp/results-rocm/README.md",
        ),
        (
            "suite-base.log",
            "/home/dead/Projects/llama.cpp-t23/suite-base.log",
        ),
    ] {
        if let Some(s) = sample(label, path) {
            v.push(s);
        }
    }
    v
}

#[test]
#[ignore = "performance measurement; run explicitly with --ignored --nocapture"]
fn bench() {
    let width = 120u16;
    let height = 40u16;
    let text_h = (height as usize).saturating_sub(4);
    println!(
        "\nrano perf — {}x{} viewport, {} text rows\n",
        width, height, text_h
    );
    println!(
        "{:<22} {:>10} {:>9} {:>9} | {:>13} {:>13} | {:>13}",
        "file", "size", "lines", "longest", "open+first hl", "keystroke", "frame (draw)"
    );
    println!("{}", "-".repeat(110));

    for s in samples() {
        let t = Instant::now();
        let buf = Buffer::from_file(&s.path).expect("read");
        let mut e = Editor::new(buf, config::Config::default());
        let open = t.elapsed();

        e.text_w = width as usize;
        e.text_h = text_h;
        e.show_line_numbers = true;
        e.ensure_wrap_prefix();
        e.adjust_scroll(text_h);
        let mid = e.bs().buf.row_count() / 2;
        e.bs_mut().cursor = crate::buffer::Pos { row: mid, col: 0 };
        e.adjust_scroll(text_h);

        // A keystroke: insert one character, re-highlight included. One insertion
        // per iteration, not a key+backspace pair, so the document grows as
        // typing does.
        let keys = 3;
        let (kmed, kp95) = time(keys, || {
            e.handle_key(KeyEvent::new(KeyCode::Char('x'), Mods::NONE));
        });

        let mut terminal =
            crate::render::Buffer::empty(crate::render::Rect::new(0, 0, width, height));
        let frames = 10;
        let (fmed, _) = time(frames, || {
            let _ = ui::draw(&mut terminal, &e);
        });

        println!(
            "{:<22} {:>10} {:>9} {:>9} | {:>13} {:>13} | {:>13}",
            s.label,
            human(s.bytes),
            s.lines,
            s.longest,
            format!("{}  ({})", ms(open.as_micros() as f64), "once"),
            format!("{} / p95 {}", ms(kmed), ms(kp95)),
            ms(fmed),
        );
    }
    println!();
    let _ = width::is_simple(&[]);
}

/// Attribute one keystroke's cost to its steps, so the O(document) step is
/// known before anything is touched.
#[test]
#[ignore = "performance measurement; run explicitly with --ignored --nocapture"]
fn bench_breakdown() {
    let paths: Vec<(&str, &str)> = vec![
        ("minified20 (20MB 1 line)", "/tmp/ranoperf/minified20.js"),
        ("minified.js (1 line)", "/tmp/ranoperf/minified.js"),
        ("oneline.txt (1 line)", "/tmp/ranoperf/oneline.txt"),
        ("big.log (30 MB)", "/tmp/ranoperf/big.log"),
        ("huge200.log (193 MB)", "/tmp/ranoperf/huge200.log"),
        ("big.rs (7 MB)", "/tmp/ranoperf/big.rs"),
    ];
    // One labelled line per metric, not a table: a mislabelled number is a real
    // risk.
    println!();
    for (label, path) in paths {
        let p = Path::new(path);
        if !p.exists() {
            continue;
        }
        let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let buf = Buffer::from_file(p).expect("read");
        let mut e = Editor::new(buf.clone(), config::Config::default());
        e.text_w = 120;
        e.text_h = 36;
        // Mid-document, so the undo snapshot and the wrap re-sum have rows
        // below them as they would when someone is typing.
        let mid = e.bs().buf.row_count() / 2;
        e.bs_mut().cursor = crate::buffer::Pos { row: mid, col: 0 };

        println!(
            "{} — {} bytes, {} rows, longest row {}",
            label,
            size,
            e.bs().buf.row_count(),
            e.bs().buf.rows().map(Vec::len).max().unwrap_or(0)
        );
        // The whole document, for scale.
        let (t, _) = time(3, || {
            e.bs_mut().hl.refresh(&buf);
        });
        println!("    {:>22}  {}", "hl.refresh (whole doc)", ms(t));
        let (t, _) = time(3, || {
            e.handle_key(KeyEvent::new(KeyCode::Char('x'), Mods::NONE));
        });
        println!("    {:>22}  {}", "edit only", ms(t));
        let (t, _) = time(3, || {
            e.handle_key(KeyEvent::new(KeyCode::Char('x'), Mods::NONE));
            e.ensure_highlight();
        });
        println!("    {:>22}  {}", "edit + highlight", ms(t));
        // The wrap table's incremental update: one row re-measured, then the
        // prefix re-summed to the end — O(rows).
        let (t, _) = time(3, || {
            let bs = e.bs_mut();
            bs.edit_gen = bs.edit_gen.wrapping_add(1);
            bs.wrap_edit = Some(crate::WrapEdit::row(bs.cursor.row));
            e.ensure_wrap_prefix();
        });
        println!("    {:>22}  {}", "wrap table (re-sum)", ms(t));
        let (t, _) = time(3, || {
            let bs = e.bs_mut();
            let r = bs.cursor.row;
            std::hint::black_box(bs.buf.rows_range(r, r + 1));
        });
        println!("    {:>22}  {}", "undo row clone", ms(t));
        // The buffer's own insert: a Vec<char> splice, O(row).
        let (t, _) = time(3, || {
            let bs = e.bs_mut();
            let (r, c) = (bs.cursor.row, bs.cursor.col);
            bs.buf.insert_char(r, c, 'z');
            bs.buf.backspace(r, c + 1);
        });
        println!("    {:>22}  {}", "buffer splice", ms(t));
        println!();
    }
}

/// What a person waits for after `rano FILE`: read, then the first highlight —
/// both before the first frame.
#[test]
#[ignore = "performance measurement; run explicitly with --ignored --nocapture"]
fn bench_open() {
    let paths: Vec<(&str, &str)> = vec![
        ("big.rs (7 MB)", "/tmp/ranoperf/big.rs"),
        ("big.md (3 MB)", "/tmp/ranoperf/big.md"),
        ("big.log (30 MB)", "/tmp/ranoperf/big.log"),
        ("huge200.log (193 MB)", "/tmp/ranoperf/huge200.log"),
    ];
    println!("\nopen — read the file, then the first highlight\n");
    println!(
        "{:<28} {:>10} {:>14} {:>14} {:>14}",
        "file", "size", "read", "first hl", "total"
    );
    println!("{}", "-".repeat(86));
    for (label, path) in paths {
        let p = Path::new(path);
        if !p.exists() {
            continue;
        }
        let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let t = Instant::now();
        let buf = Buffer::from_file(p).expect("read");
        let read = t.elapsed();
        let mut e = Editor::new(buf, config::Config::default());
        e.text_w = 120;
        e.text_h = 36;
        let t = Instant::now();
        e.ensure_wrap_prefix();
        e.ensure_highlight();
        let first = t.elapsed();
        println!(
            "{:<28} {:>10} {:>14} {:>14} {:>14}",
            label,
            human(size),
            ms(read.as_micros() as f64),
            ms(first.as_micros() as f64),
            ms((read + first).as_micros() as f64),
        );
    }
    println!();
}

/// The read path, time AND memory. `Buffer`'s text model is `Vec<Vec<char>>`,
/// and a `char` is four bytes.
#[test]
#[ignore = "performance measurement; run explicitly with --ignored --nocapture"]
fn bench_read() {
    /// Peak RSS in KiB from the kernel — a high-water mark, so read once at
    /// the end, not per file.
    fn peak_rss_kib() -> u64 {
        let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        for line in s.lines() {
            if let Some(rest) = line.strip_prefix("VmHWM:") {
                return rest
                    .trim()
                    .trim_end_matches(" kB")
                    .trim()
                    .parse()
                    .unwrap_or(0);
            }
        }
        0
    }
    fn rss_kib() -> u64 {
        let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        for line in s.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                return rest
                    .trim()
                    .trim_end_matches(" kB")
                    .trim()
                    .parse()
                    .unwrap_or(0);
            }
        }
        0
    }

    let paths: Vec<(&str, &str)> = vec![
        ("big.rs (7 MB)", "/tmp/ranoperf/big.rs"),
        ("big.log (30 MB)", "/tmp/ranoperf/big.log"),
        ("huge200.log (193 MB)", "/tmp/ranoperf/huge200.log"),
    ];
    println!("\nread — time and memory, one file per process\n");
    println!(
        "{:<26} {:>10} {:>10} {:>12} {:>14} {:>10}",
        "file", "size", "chars", "read", "RSS delta", "bytes/char"
    );
    println!("{}", "-".repeat(90));
    for (label, path) in paths {
        let p = Path::new(path);
        if !p.exists() {
            continue;
        }
        let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let before = rss_kib();
        let t = Instant::now();
        let buf = Buffer::from_file(p).expect("read");
        let read = t.elapsed();
        let after = rss_kib();
        let chars: usize = buf.rows().map(Vec::len).sum();
        let delta = after.saturating_sub(before);
        println!(
            "{:<26} {:>10} {:>10} {:>12} {:>14} {:>10.2}",
            label,
            human(size),
            chars,
            ms(read.as_micros() as f64),
            human(delta * 1024),
            if chars > 0 {
                delta as f64 * 1024.0 / chars as f64
            } else {
                0.0
            }
        );
        std::hint::black_box(&buf);
        drop(buf);
    }
    // The arithmetic behind the RSS column, stated so it needs no trust.
    let c = std::mem::size_of::<char>();
    let v = std::mem::size_of::<Vec<char>>();
    println!("\nsize_of::<char>() = {c} bytes; size_of::<Vec<char>>() = {v} bytes (per LINE)");
    println!(
        "so a row of n characters costs 4n + {v} + allocator overhead, and a 1-byte-per-character"
    );
    println!("file becomes at least 4 bytes per character before it is editable.");
    println!("\npeak RSS for the process: {} KiB", peak_rss_kib());
    println!();
}

/// The read path, phase by phase: read bytes, validate UTF-8, look for CRLF,
/// convert to `Vec<char>` — the conversion costs both time and memory.
#[test]
#[ignore = "performance measurement; run explicitly with --ignored --nocapture"]
fn bench_read_phases() {
    let paths: Vec<(&str, &str)> = vec![
        ("big.rs (7 MB)", "/tmp/ranoperf/big.rs"),
        ("big.log (30 MB)", "/tmp/ranoperf/big.log"),
        ("huge200.log (193 MB)", "/tmp/ranoperf/huge200.log"),
    ];
    println!("\nread phases — median of 3, ms\n");
    println!(
        "{:<26} {:>10} {:>12} {:>12} {:>14} {:>14}",
        "file", "size", "read+utf8", "crlf scan", "chars convert", "total"
    );
    println!("{}", "-".repeat(94));
    for (label, path) in paths {
        let p = Path::new(path);
        if !p.exists() {
            continue;
        }
        let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let (t_read, _) = time(3, || {
            let text = fs::read_to_string(p).expect("read");
            std::hint::black_box(text.len());
        });
        let text = fs::read_to_string(p).expect("read");
        let (t_crlf, _) = time(3, || {
            std::hint::black_box(text.contains("\r\n"));
        });
        let (t_chars, _) = time(3, || {
            let lines: Vec<Vec<char>> = text.lines().map(|l| l.chars().collect()).collect();
            std::hint::black_box(lines.len());
        });
        let (t_all, _) = time(3, || {
            let b = Buffer::from_file(p).expect("read");
            std::hint::black_box(b.row_count());
        });
        println!(
            "{:<26} {:>10} {:>12} {:>12} {:>14} {:>14}",
            label,
            human(size),
            ms(t_read),
            ms(t_crlf),
            ms(t_chars),
            ms(t_all),
        );
    }
    println!();
}

/// What a line index costs built from BYTES: in UTF-8 a 0x0A byte is always a
/// newline (no multi-byte sequence contains one), so the row index needs no
/// decoding — which is what makes "load only the viewport" possible.
#[test]
#[ignore = "performance measurement; run explicitly with --ignored --nocapture"]
fn bench_line_index() {
    let paths: Vec<(&str, &str)> = vec![
        ("big.rs (7 MB)", "/tmp/ranoperf/big.rs"),
        ("big.log (30 MB)", "/tmp/ranoperf/big.log"),
        ("huge200.log (193 MB)", "/tmp/ranoperf/huge200.log"),
    ];
    println!("\nline index from bytes — median of 3\n");
    println!(
        "{:<26} {:>10} {:>10} {:>14} {:>16} {:>14}",
        "file", "size", "lines", "byte scan", "index memory", "vs decode"
    );
    println!("{}", "-".repeat(96));
    for (label, path) in paths {
        let p = Path::new(path);
        if !p.exists() {
            continue;
        }
        let bytes = fs::read(p).expect("read");
        let size = bytes.len();
        let (t_scan, _) = time(3, || {
            let mut starts: Vec<u64> = Vec::new();
            for (i, b) in bytes.iter().enumerate() {
                if *b == b'\n' {
                    starts.push(i as u64);
                }
            }
            std::hint::black_box(starts.len());
        });
        // What the index costs to keep, against decoding the whole file.
        let mut starts: Vec<u64> = Vec::new();
        for (i, b) in bytes.iter().enumerate() {
            if *b == b'\n' {
                starts.push(i as u64);
            }
        }
        let (t_decode, _) = time(3, || {
            let text = String::from_utf8(bytes.clone()).expect("utf8");
            let lines: Vec<Vec<char>> = text.lines().map(|l| l.chars().collect()).collect();
            std::hint::black_box(lines.len());
        });
        println!(
            "{:<26} {:>10} {:>10} {:>14} {:>16} {:>14}",
            label,
            human(size as u64),
            starts.len() + 1,
            ms(t_scan),
            human(starts.len() as u64 * 8),
            ms(t_decode),
        );
    }
    println!();
}

/// Time to the first frame — the freeze a person experiences. The second column
/// hoists the read onto a worker thread (as `exec.rs` and `lsp.rs` do), so the
/// frame is drawn from an empty buffer and the wait is one frame.
#[test]
#[ignore = "performance measurement; run explicitly with --ignored --nocapture"]
fn bench_cold_open() {
    let paths: Vec<(&str, &str)> = vec![
        ("big.rs (7 MB)", "/tmp/ranoperf/big.rs"),
        ("big.log (30 MB)", "/tmp/ranoperf/big.log"),
        ("huge200.log (193 MB)", "/tmp/ranoperf/huge200.log"),
    ];
    println!("\ntime to first frame — the freeze, and the floor under it\n");
    println!(
        "{:<26} {:>10} {:>16} {:>16} {:>14}",
        "file", "size", "today (blocking)", "read off-thread", "first frame"
    );
    println!("{}", "-".repeat(88));
    for (label, path) in paths {
        let p = Path::new(path);
        if !p.exists() {
            continue;
        }
        let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);

        let t = Instant::now();
        let buf = Buffer::from_file(p).expect("read");
        let mut e = Editor::new(buf, config::Config::default());
        e.text_w = 120;
        e.text_h = 36;
        e.ensure_wrap_prefix();
        e.ensure_highlight();
        let mut terminal = crate::render::Buffer::empty(crate::render::Rect::new(0, 0, 120, 40));
        ui::draw(&mut terminal, &e);
        let today = t.elapsed();

        // The read on a worker; the wait is the frame the loader owes the
        // user, not the read.
        let t = Instant::now();
        let (tx, rx) = std::sync::mpsc::channel::<Buffer>();
        let path_buf = p.to_path_buf();
        std::thread::spawn(move || {
            let _ = tx.send(Buffer::from_file(&path_buf).expect("worker read"));
        });
        let mut e = Editor::new(Buffer::new(), config::Config::default());
        e.text_w = 120;
        e.text_h = 36;
        let mut terminal = crate::render::Buffer::empty(crate::render::Rect::new(0, 0, 120, 40));
        ui::draw(&mut terminal, &e);
        let off_thread = t.elapsed();
        let read = rx.recv().expect("worker sent the buffer");
        std::hint::black_box(read.row_count());

        println!(
            "{:<26} {:>10} {:>16} {:>16} {:>14}",
            label,
            human(size),
            ms(today.as_micros() as f64),
            ms(off_thread.as_micros() as f64),
            ms(off_thread.as_micros() as f64),
        );
    }
    println!("\n(the read still has to finish before the text appears; the point is that the");
    println!("window and its chrome are up, and the event loop is running, while it does)");
    println!();
}

/// Time to the first screenful: the top of the file does not need the whole
/// file. Reads in chunks, stops at a viewport, and bounds cancellation at one
/// chunk — `read_to_string` cannot be abandoned.
#[test]
#[ignore = "performance measurement; run explicitly with --ignored --nocapture"]
fn bench_first_screen() {
    const ROWS: usize = 40;
    /// Read granularity: one page-cache-friendly read, ~800 rows of a log.
    const CHUNK: usize = 64 * 1024;

    let paths: Vec<(&str, &str)> = vec![
        ("big.rs (7 MB)", "/tmp/ranoperf/big.rs"),
        ("big.log (30 MB)", "/tmp/ranoperf/big.log"),
        ("huge200.log (193 MB)", "/tmp/ranoperf/huge200.log"),
    ];
    println!("\ntime to the first screenful of text — {ROWS} rows, {CHUNK}-byte chunks\n");
    println!(
        "{:<26} {:>10} {:>14} {:>12} {:>16} {:>16}",
        "file", "size", "first screen", "bytes read", "whole file", "cancel seen"
    );
    println!("{}", "-".repeat(100));
    for (label, path) in paths {
        let p = Path::new(path);
        if !p.exists() {
            continue;
        }
        let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);

        let (t_screen, bytes_read) = {
            use std::io::Read as _;
            let mut f = fs::File::open(p).expect("open");
            let t = Instant::now();
            let mut buf = vec![0u8; CHUNK];
            let mut text = String::new();
            let mut total = 0usize;
            loop {
                let n = f.read(&mut buf).expect("read");
                if n == 0 {
                    break;
                }
                total += n;
                text.push_str(&String::from_utf8_lossy(&buf[..n]));
                if text.matches('\n').count() >= ROWS {
                    break;
                }
            }
            let lines: Vec<Vec<char>> = text
                .lines()
                .take(ROWS)
                .map(|l| l.chars().collect())
                .collect();
            std::hint::black_box(lines.len());
            (t.elapsed(), total)
        };

        let t = Instant::now();
        let whole = Buffer::from_file(p).expect("read");
        let whole_t = t.elapsed();
        std::hint::black_box(whole.row_count());

        // Cancellation: the flag is checked per chunk, so the bound is one
        // chunk, not one file.
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let f2 = flag.clone();
        let t = Instant::now();
        let handle = std::thread::spawn(move || {
            use std::io::Read as _;
            let mut f = fs::File::open(p).expect("open");
            let mut buf = vec![0u8; CHUNK];
            let mut n_reads = 0usize;
            loop {
                if f2.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                match f.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => n_reads += 1,
                }
            }
            n_reads
        });
        std::thread::sleep(Duration::from_millis(5));
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
        let cancel_latency = t.elapsed();
        let _ = handle.join();

        println!(
            "{:<26} {:>10} {:>14} {:>12} {:>16} {:>16}",
            label,
            human(size),
            ms(t_screen.as_micros() as f64),
            human(bytes_read as u64),
            ms(whole_t.as_micros() as f64),
            ms(cancel_latency.as_micros() as f64),
        );
    }
    println!(
        "\n(first screen = read until {ROWS} newlines; cancel seen = ~one chunk after the flag)"
    );
    println!();
}

/// A prototype of lazy loading: the file stays on disk, an index is built from
/// its BYTES, rows are decoded on demand.
mod lazy {
    use std::fs::File;
    use std::io::{self, Read};
    use std::os::unix::fs::FileExt;

    /// One bit per row: "every character is one column and no tab", not "the
    /// row is ASCII" — most non-ASCII text wraps exactly like ASCII.
    #[derive(Default)]
    pub struct Bits(Vec<u64>);

    impl Bits {
        fn push(&mut self, r: usize, v: bool) {
            if r / 64 == self.0.len() {
                self.0.push(0);
            }
            if v {
                self.0[r / 64] |= 1 << (r % 64);
            }
        }
        pub fn get(&self, r: usize) -> bool {
            self.0.get(r / 64).is_some_and(|w| w & (1 << (r % 64)) != 0)
        }
        pub fn bytes(&self) -> usize {
            self.0.len() * 8
        }
    }

    /// Does the UTF-8 sequence at `b[i]` occupy exactly one column, and is it
    /// not a tab? From bytes; the 3-4 byte cases need the codepoint, which is
    /// arithmetic on the sequence. Returns `(width_is_one, sequence_len)`.
    fn narrow_here(b: &[u8], i: usize) -> (bool, usize) {
        let x = b[i];
        match x {
            0x09 => (false, 1),       // tab: expands, so not one column
            0x00..=0x7f => (true, 1), // ASCII
            // U+0080..=U+07FF: Latin-1, Greek, Cyrillic, Hebrew, Arabic — narrow.
            0xc2..=0xdf => (true, 2),
            0xe0..=0xef => {
                // U+0800..U+FFFF: CJK and kana are two columns; Indic, Thai and
                // the rest are one. The codepoint decides.
                if i + 2 >= b.len() {
                    return (false, 1);
                }
                let cp = ((x as u32 & 0x0f) << 12)
                    | ((b[i + 1] as u32 & 0x3f) << 6)
                    | (b[i + 2] as u32 & 0x3f);
                (!crate::width::is_wide_cp(cp), 3)
            }
            0xf0..=0xf4 => {
                if i + 3 >= b.len() {
                    return (false, 1);
                }
                let cp = ((x as u32 & 0x07) << 18)
                    | ((b[i + 1] as u32 & 0x3f) << 12)
                    | ((b[i + 2] as u32 & 0x3f) << 6)
                    | (b[i + 3] as u32 & 0x3f);
                (!crate::width::is_wide_cp(cp), 4)
            }
            // A continuation byte where a lead was expected, a surrogate or an
            // overlong: treat as wide so the row takes the decoding path.
            _ => (false, 1),
        }
    }

    /// The file, indexed but not decoded.
    pub struct Lazy {
        file: File,
        /// Byte offset of each row's first byte; `starts.len()` is the row
        /// count. The end of a row is the next start minus one (the newline),
        /// except for the last row, whose end is `last_end`.
        starts: Vec<u64>,
        /// End of the final row's CONTENT: a file ending in a newline has no
        /// phantom empty final row.
        last_end: u64,
        ascii: Bits,
        /// One bit per row: every BYTE is ASCII, so `char_count == byte_len`.
        pure_ascii: Bits,
        /// Char counts for non-pure-ASCII rows, `(row, chars)`, ascending; empty
        /// for an all-ASCII file, which is why the index stays small.
        non_ascii_chars: Vec<(u32, u32)>,
        size: u64,
    }

    impl Lazy {
        /// Stream the file once, recording where each row starts and whether it
        /// is ASCII. No decoding, no `char` is constructed.
        pub fn open(path: &std::path::Path) -> io::Result<Self> {
            let mut file = File::open(path)?;
            let size = file.metadata()?.len();
            let mut starts = vec![0u64];
            let mut ascii = Bits::default();
            let mut pure_ascii = Bits::default();
            let mut buf = vec![0u8; 1 << 16];
            let mut row_narrow = true;
            let mut row_ascii = true;
            let mut row_chars = 0usize;
            let mut non_ascii_chars: Vec<(u32, u32)> = Vec::new();
            let mut offset = 0u64;
            loop {
                let n = file.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                let chunk = &buf[..n];
                // Whole-chunk fast path: an ASCII chunk has no multi-byte
                // sequences, so a row's char count IS its byte count — nothing
                // to store. Every source file and log takes it.
                if chunk.is_ascii() {
                    if chunk.contains(&b'\t') {
                        row_narrow = false;
                    }
                    for (i, b) in chunk.iter().enumerate() {
                        if *b == b'\n' {
                            let r = starts.len() - 1;
                            ascii.push(r, row_narrow);
                            pure_ascii.push(r, true);
                            starts.push(offset + i as u64 + 1);
                            row_narrow = true;
                        }
                    }
                    offset += n as u64;
                    continue;
                }
                // Mixed or non-ASCII: per-character, deciding per sequence.
                let mut i = 0usize;
                while i < chunk.len() {
                    let x = chunk[i];
                    if x == b'\n' {
                        let r = starts.len() - 1;
                        ascii.push(r, row_narrow);
                        pure_ascii.push(r, row_ascii);
                        if !row_ascii {
                            non_ascii_chars.push((r as u32, row_chars as u32));
                        }
                        starts.push(offset + i as u64 + 1);
                        row_narrow = true;
                        row_ascii = true;
                        row_chars = 0;
                        i += 1;
                        continue;
                    }
                    if x < 0x80 {
                        if x == 0x09 {
                            row_narrow = false;
                        }
                        row_chars += 1;
                        i += 1;
                        continue;
                    }
                    row_ascii = false;
                    let (narrow, len) = narrow_here(chunk, i);
                    if !narrow {
                        row_narrow = false;
                    }
                    row_chars += 1;
                    i += len;
                }
                offset += n as u64;
            }
            // `starts` holds one entry per row plus a phantom entry for the
            // row a trailing newline would begin; resolve which, and push the
            // final row's flags (no newline ended it).
            let last_end;
            if size == 0 {
                last_end = 0;
            } else if starts.last().copied() == Some(size) {
                starts.pop(); // the file ended in a newline: no phantom row
                last_end = size - 1;
            } else {
                last_end = size;
                let r = starts.len() - 1;
                ascii.push(r, row_narrow);
                pure_ascii.push(r, row_ascii);
                if !row_ascii {
                    non_ascii_chars.push((r as u32, row_chars as u32));
                }
            }
            if starts.is_empty() {
                starts.push(0);
                ascii.push(0, true); // an empty file is one empty ASCII row
                pure_ascii.push(0, true);
            }
            Ok(Self {
                file,
                starts,
                last_end,
                ascii,
                pure_ascii,
                non_ascii_chars,
                size,
            })
        }

        pub fn rows(&self) -> usize {
            self.starts.len()
        }

        /// Byte range of row `r`'s CONTENT, the newline excluded.
        pub fn byte_range(&self, r: usize) -> (u64, u64) {
            let start = self.starts[r];
            let end = match self.starts.get(r + 1) {
                Some(next) => next.saturating_sub(1), // one back over the '\n'
                None => self.last_end,
            };
            (start, end.max(start).min(self.size))
        }

        /// Byte length of row `r` — known without decoding anything.
        pub fn byte_len(&self, r: usize) -> u64 {
            let (a, b) = self.byte_range(r);
            b - a
        }

        /// Is row `r` pure ASCII? Then `byte_len == char_count`, and its wrap
        /// segments are `ceil(byte_len / view_w)` — exactly, with no decode.
        pub fn is_narrow(&self, r: usize) -> bool {
            self.ascii.get(r)
        }

        /// Characters in row `r`: free when the row is pure ASCII, else one
        /// binary search into a list that is empty for an ASCII file.
        pub fn char_count(&self, r: usize) -> Option<u64> {
            if self.pure_ascii.get(r) {
                return Some(self.byte_len(r));
            }
            self.non_ascii_chars
                .binary_search_by_key(&(r as u32), |(row, _)| *row)
                .ok()
                .map(|i| self.non_ascii_chars[i].1 as u64)
        }

        /// Decode rows `[first, last]` — the only place bytes become chars or
        /// the disk is touched after `open`.
        pub fn decode(&self, first: usize, last: usize) -> io::Result<Vec<Vec<char>>> {
            let last = last.min(self.rows().saturating_sub(1));
            let lo = self.starts[first];
            // Up to the END OF CONTENT of the last row, so `split('\n')`
            // yields exactly the rows asked for, with no trailing "".
            let hi = self.byte_range(last).1;
            let mut buf = vec![0u8; (hi - lo) as usize];
            self.file.read_exact_at(&mut buf, lo)?;
            let text = String::from_utf8(buf)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            Ok(text
                .split('\n')
                .map(|l| l.strip_suffix('\r').unwrap_or(l).chars().collect())
                .collect())
        }

        pub fn index_bytes(&self) -> usize {
            self.starts.capacity() * 8
                + self.non_ascii_chars.capacity() * 8
                + self.ascii.bytes()
                + self.pure_ascii.bytes()
        }
    }
}

/// Does the lazy path agree with the eager one on every row, and what does it
/// cost?
#[test]
#[ignore = "performance measurement; run explicitly with --ignored --nocapture"]
fn bench_lazy_is_correct_and_cheap() {
    let paths: Vec<(&str, &str)> = vec![
        ("big.rs (7 MB)", "/tmp/ranoperf/big.rs"),
        ("big.log (30 MB)", "/tmp/ranoperf/big.log"),
        ("huge200.log (193 MB)", "/tmp/ranoperf/huge200.log"),
        // Multibyte, so the byte scan must not mistake a continuation byte
        // for a newline.
        ("cjk-check.md", "/tmp/cjk-check.md"),
    ];
    println!("\nlazy loading — index cost, on-demand windows, and agreement with eager decode\n");
    println!(
        "{:<24} {:>10} {:>8} {:>12} {:>12} {:>14} {:>10}",
        "file", "size", "rows", "index", "index mem", "first window", "all match"
    );
    println!("{}", "-".repeat(96));
    for (label, path) in paths {
        let p = Path::new(path);
        if !p.exists() {
            continue;
        }
        let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);

        // What the index costs to build, and to keep.
        let rss_before = std::fs::read_to_string("/proc/self/status")
            .unwrap_or_default()
            .lines()
            .find_map(|l| l.strip_prefix("VmRSS:"))
            .and_then(|v| v.trim().trim_end_matches(" kB").trim().parse::<u64>().ok())
            .unwrap_or(0);
        let t = Instant::now();
        let lazy = lazy::Lazy::open(p).expect("index");
        let index_t = t.elapsed();
        let rss_after = std::fs::read_to_string("/proc/self/status")
            .unwrap_or_default()
            .lines()
            .find_map(|l| l.strip_prefix("VmRSS:"))
            .and_then(|v| v.trim().trim_end_matches(" kB").trim().parse::<u64>().ok())
            .unwrap_or(0);

        // A window on demand: the first screen, and one deep in the file.
        let t = Instant::now();
        let first = lazy.decode(0, 39).expect("decode first window");
        let first_t = t.elapsed();
        let deep_row = lazy.rows() / 2;
        let t = Instant::now();
        let deep = lazy
            .decode(deep_row, deep_row + 39)
            .expect("decode deep window");
        let deep_t = t.elapsed();

        // The correctness question: every row decoded lazily against the eager
        // path, with no sampling.
        let eager = Buffer::from_file(p).expect("eager read");
        let mut cols: Vec<(usize, usize)> = (0..lazy.rows()).map(|r| (r, r)).collect();
        cols.extend((0..lazy.rows()).map(|r| (r, r)));
        let mut mismatch = 0usize;
        let mut checked = 0usize;
        if lazy.rows() > 0 {
            let all = lazy
                .decode(0, lazy.rows().saturating_sub(1))
                .expect("decode all");
            if all.len() != eager.row_count() {
                mismatch += 1;
            }
            for (r, (got, want)) in all.iter().zip(eager.rows()).enumerate() {
                checked += 1;
                if got != want {
                    if mismatch < 3 {
                        println!(
                            "    MISMATCH row {r}: lazy {:?} vs eager {:?}",
                            got.iter().take(30).collect::<String>(),
                            want.iter().take(30).collect::<String>()
                        );
                    }
                    mismatch += 1;
                }
            }
        }
        // The claim that makes wrapping possible without decoding: for a
        // narrow row, segment count is ceil(chars / view_w), exactly — verified
        // against the decoded rows.
        let vw = 100u64;
        let mut seg_mismatch = 0usize;
        let mut non_ascii_rows = 0usize;
        let mut chars_mismatch = 0usize;
        for r in 0..lazy.rows() {
            if lazy.is_narrow(r) {
                // Segment count from bytes alone: ceil(chars / view_w), chars
                // counted from lead bytes, never decoded.
                let from_index = lazy
                    .char_count(r)
                    .expect("narrow rows have a count")
                    .div_ceil(vw)
                    .max(1) as usize;
                let from_chars = eager.row(r).len().div_ceil(vw as usize).max(1);
                if from_index != from_chars {
                    seg_mismatch += 1;
                }
                if lazy.char_count(r) != Some(eager.row(r).len() as u64) {
                    chars_mismatch += 1;
                }
            } else {
                non_ascii_rows += 1;
            }
            let _ = lazy.byte_range(r);
        }
        let _ = cols;

        println!(
            "{:<24} {:>10} {:>8} {:>12} {:>12} {:>14} {:>10}",
            label,
            human(size),
            lazy.rows(),
            ms(index_t.as_micros() as f64),
            human((rss_after.saturating_sub(rss_before)) * 1024),
            format!(
                "{} / deep {}",
                ms(first_t.as_micros() as f64),
                ms(deep_t.as_micros() as f64)
            ),
            if mismatch == 0 && seg_mismatch == 0 && chars_mismatch == 0 {
                format!("yes {checked}/{checked}")
            } else {
                format!(
                    "NO {} rows, {} seg, {} chars",
                    mismatch, seg_mismatch, chars_mismatch
                )
            },
        );
        println!(
            "{:<24}   from bytes alone: chars exact on {} rows, segment counts exact on \
             {} NARROW rows ({} wide/tab rows decoded to measure)",
            "",
            checked,
            lazy.rows() - non_ascii_rows,
            non_ascii_rows
        );
        std::hint::black_box((first.len(), deep.len(), lazy.index_bytes()));
    }
    println!("\n(first window = rows 0..40; deep = 40 rows from the middle of the file)");
    println!();
}

/// Encoding detection does not need the whole file: a BOM is four bytes and a
/// valid UTF-8 prefix is the evidence (`chardetng` is designed for that too).
/// Measures deciding from a prefix, and whether it agrees with the whole file.
#[test]
#[ignore = "performance measurement; run explicitly with --ignored --nocapture"]
fn bench_detect_from_prefix() {
    /// The prefix the ladder looks at: one page-cache read, big enough for a
    /// BOM, a shebang and many kilobytes of text.
    const PREFIX: usize = 64 * 1024;

    /// The std-only rungs: BOM sniffing, then "does this prefix validate as
    /// UTF-8". The legacy detector is fed the same prefix.
    fn sniff(prefix: &[u8]) -> &'static str {
        if prefix.starts_with(b"\xef\xbb\xbf") {
            return "utf-8 (BOM)";
        }
        if prefix.starts_with(b"\xff\xfe\x00\x00") || prefix.starts_with(b"\x00\x00\xfe\xff") {
            return "utf-32 (BOM)";
        }
        if prefix.starts_with(b"\xff\xfe") {
            return "utf-16le (BOM)";
        }
        if prefix.starts_with(b"\xfe\xff") {
            return "utf-16be (BOM)";
        }
        match std::str::from_utf8(prefix) {
            Ok(_) => "utf-8 (prefix validates)",
            // Not valid: legacy, or the prefix ended mid-sequence — for a
            // prefix that trailing partial sequence is expected, not evidence.
            Err(e) if e.error_len().is_none() => "utf-8 (prefix cut mid-sequence)",
            Err(_) => "legacy -> detector",
        }
    }

    let paths: Vec<(&str, &str)> = vec![
        ("big.rs (7 MB)", "/tmp/ranoperf/big.rs"),
        ("big.log (30 MB)", "/tmp/ranoperf/big.log"),
        ("huge200.log (193 MB)", "/tmp/ranoperf/huge200.log"),
        ("utf8-bom.txt", "/tmp/ranoperf/utf8-bom.txt"),
        ("utf16le-bom.txt", "/tmp/ranoperf/utf16le-bom.txt"),
        ("latin1.txt", "/tmp/ranoperf/latin1.txt"),
        ("cjk-check.md", "/tmp/cjk-check.md"),
    ];
    println!("\nencoding from a {PREFIX}-byte prefix — cost, and agreement with the whole file\n");
    println!(
        "{:<24} {:>10} {:>16} {:>14} {:>18} {:>18}",
        "file", "size", "prefix read", "whole-file scan", "prefix says", "whole file says"
    );
    println!("{}", "-".repeat(106));
    for (label, path) in paths {
        let p = Path::new(path);
        if !p.exists() {
            continue;
        }
        let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);

        let (t_prefix, prefix_says) = {
            use std::io::Read as _;
            let t = Instant::now();
            let mut f = fs::File::open(p).expect("open");
            let mut buf = vec![0u8; PREFIX];
            let n = f.read(&mut buf).expect("read");
            buf.truncate(n);
            let says = sniff(&buf);
            (t.elapsed(), says)
        };

        // The whole file, for contrast: the decode that lazy loading avoids.
        let (t_all, all_says) = {
            let t = Instant::now();
            let bytes = fs::read(p).expect("read");
            let says = sniff(&bytes);
            (t.elapsed(), says)
        };

        println!(
            "{:<24} {:>10} {:>16} {:>14} {:>18} {:>18}",
            label,
            human(size),
            ms(t_prefix.as_micros() as f64),
            ms(t_all.as_micros() as f64),
            prefix_says,
            all_says
        );
    }
    println!(
        "\n(a prefix that validates as UTF-8 is the evidence; a prefix cut mid-sequence is not,"
    );
    println!("and a prefix that is not valid UTF-8 at all is what sends the read to the detector)");
    println!();
}

/// Which EDIT operations scale with the document? Each row of the table is one
/// thing a keystroke can do, at two file sizes: a cost that scales with the
/// file is a violation; one that tracks the ROW is the floor.
#[test]
#[ignore = "performance measurement; run explicitly with --ignored --nocapture"]
fn bench_edit_scaling() {
    let paths: Vec<(&str, &str)> = vec![
        ("big.log (30 MB)", "/tmp/ranoperf/big.log"),
        ("huge200.log (193 MB)", "/tmp/ranoperf/huge200.log"),
    ];
    println!("\nedit operations vs document size — median of 5\n");
    println!(
        "{:<24} {:>10} {:>14} {:>14} {:>14} {:>14} {:>14}",
        "file", "rows", "type a char", "insert a line", "delete a line", "undo one", "join lines"
    );
    println!("{}", "-".repeat(112));
    for (label, path) in paths {
        let p = Path::new(path);
        if !p.exists() {
            continue;
        }
        let mut buf = Buffer::from_file(p).expect("read");
        let rows = buf.row_count();
        // Edit at the START: the worst case for anything that shifts the lines
        // after the edit point.
        let (row, col) = (0usize, 0usize);

        let (t_char, _) = time(5, || {
            buf.insert_char(row, col, 'x');
            buf.backspace(row, col + 1);
        });
        let (t_ins, _) = time(5, || {
            let at = buf.insert_lines_at(row, vec![vec!['x']]);
            let _ = at;
            buf.remove_row(row);
        });
        let (t_del, _) = time(5, || {
            let mut second = buf.row(row + 1).clone();
            buf.insert_row(row + 1, second.clone());
            second.clear();
            buf.remove_row(row + 1);
        });
        // Undo: what `begin_action` + `finish_step` snapshot for one insertion.
        let (t_undo, _) = time(5, || {
            let r = buf.row(row).clone();
            std::hint::black_box(r);
        });
        let (t_join, _) = time(5, || {
            let l = buf.remove_row(row);
            buf.insert_row(row, l);
        });

        println!(
            "{:<24} {:>10} {:>14} {:>14} {:>14} {:>14} {:>14}",
            label,
            rows,
            ms(t_char),
            ms(t_ins),
            ms(t_del),
            ms(t_undo),
            ms(t_join),
        );
    }
    println!("\n(scaled with the file = a violation; tracking the row = the floor)");
    println!();
}

/// Does chunking the row store fix the line-insert violation? A chunked store
/// makes the insert a memmove of one CHUNK, and keeps line lookup O(1) — the
/// property the piece table gives up.
mod chunked {
    /// Rows per chunk: 8 KiB of pointers to shift on an insert, at any file
    /// size.
    const CHUNK: usize = 1024;

    /// A row store with O(1) lookup and O(chunk) structural edits.
    pub struct Chunked {
        chunks: Vec<Vec<Vec<char>>>,
        rows: usize,
    }

    impl Chunked {
        pub fn from_rows(rows: Vec<Vec<char>>) -> Self {
            let mut chunks: Vec<Vec<Vec<char>>> = Vec::new();
            let mut it = rows.into_iter().peekable();
            while it.peek().is_some() {
                chunks.push(it.by_ref().take(CHUNK).collect());
            }
            let n = chunks.iter().map(Vec::len).sum();
            Self { chunks, rows: n }
        }

        pub fn rows(&self) -> usize {
            self.rows
        }

        /// O(1): which chunk, and where in it.
        fn locate(&self, r: usize) -> (usize, usize) {
            let c = r / CHUNK;
            (c.min(self.chunks.len().saturating_sub(1)), r % CHUNK)
        }

        pub fn row(&self, r: usize) -> &[char] {
            let (c, o) = self.locate(r);
            self.chunks
                .get(c)
                .and_then(|ch| ch.get(o))
                .map(Vec::as_slice)
                .unwrap_or(&[])
        }

        /// Insert a row: O(CHUNK), not O(rows).
        pub fn insert(&mut self, r: usize, row: Vec<char>) {
            if self.chunks.is_empty() {
                self.chunks.push(vec![row]);
                self.rows = 1;
                return;
            }
            let (c, o) = self.locate(r);
            let chunk = &mut self.chunks[c];
            let at = o.min(chunk.len());
            chunk.insert(at, row);
            self.rows += 1;
            if chunk.len() > CHUNK * 2 {
                let tail = chunk.split_off(CHUNK);
                self.chunks.insert(c + 1, tail);
            }
        }

        pub fn remove(&mut self, r: usize) -> Vec<char> {
            let (c, o) = self.locate(r);
            let out = if let Some(chunk) = self.chunks.get_mut(c) {
                if o < chunk.len() {
                    chunk.remove(o)
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };
            self.rows = self.rows.saturating_sub(1);
            if self.chunks.get(c).is_some_and(|ch| ch.is_empty()) && self.chunks.len() > 1 {
                self.chunks.remove(c);
            }
            out
        }
    }
}

/// The chunked store against the plain one, on the operations that scaled.
#[test]
#[ignore = "performance measurement; run explicitly with --ignored --nocapture"]
fn bench_chunked_fixes_the_scaling() {
    let paths: Vec<(&str, &str)> = vec![
        ("big.rs (360k rows)", "/tmp/ranoperf/big.rs"),
        ("big.log (400k rows)", "/tmp/ranoperf/big.log"),
        ("huge200.log (2.6M rows)", "/tmp/ranoperf/huge200.log"),
    ];
    println!("\nchunked row store vs Vec<Vec<char>> — median of 5, µs\n");
    println!(
        "{:<26} {:>10} {:>16} {:>16} {:>16} {:>16} {:>16}",
        "file",
        "rows",
        "plain insert",
        "chunked insert",
        "plain lookup",
        "chunked lookup",
        "chunked del"
    );
    println!("{}", "-".repeat(120));
    for (label, path) in paths {
        let p = Path::new(path);
        if !p.exists() {
            continue;
        }
        let buf = Buffer::from_file(p).expect("read");
        let rows = buf.row_count();

        let mut plain = buf.to_lines();
        let (t_plain_ins, _) = time(5, || {
            plain.insert(0, vec!['x']);
            plain.remove(0);
        });
        let (t_plain_get, _) = time(5, || {
            let r = plain.len() / 2;
            std::hint::black_box(&plain[r]);
        });

        let mut ch = chunked::Chunked::from_rows(buf.to_lines());
        assert_eq!(ch.rows(), rows, "the chunked store must hold every row");
        // Correctness, not just speed: every row reads back identically and
        // structural edits keep the numbering right.
        for r in 0..rows {
            assert_eq!(ch.row(r), buf.row(r).as_slice(), "row {r} differs");
        }
        let mid = rows / 2;
        ch.insert(mid, vec!['Z']);
        assert_eq!(ch.rows(), rows + 1);
        assert_eq!(ch.row(mid), &['Z']);
        assert_eq!(ch.row(mid + 1), buf.row(mid).as_slice(), "shifted row");
        assert_eq!(ch.row(mid - 1), buf.row(mid - 1).as_slice(), "row before");
        assert_eq!(ch.remove(mid), vec!['Z']);
        assert_eq!(ch.rows(), rows);
        for r in [0usize, mid - 1, mid, rows - 1] {
            assert_eq!(ch.row(r), buf.row(r).as_slice(), "row {r} after the edit");
        }
        let (t_ch_ins, _) = time(5, || {
            ch.insert(0, vec!['x']);
            ch.remove(0);
        });
        let (t_ch_get, _) = time(5, || {
            let r = ch.rows() / 2;
            std::hint::black_box(ch.row(r));
        });
        let (t_ch_del, _) = time(5, || {
            ch.insert(0, vec!['x']);
            let _ = ch.remove(0);
        });

        println!(
            "{:<26} {:>10} {:>16} {:>16} {:>16} {:>16} {:>16}",
            label,
            rows,
            ms(t_plain_ins),
            ms(t_ch_ins),
            ms(t_plain_get),
            ms(t_ch_get),
            ms(t_ch_del),
        );
    }
    println!("\n(insert at row 0: the worst case for anything that shifts what follows)");
    println!();
}

/// Scrolling, profiled — meant to be run under `perf record`, so the split
/// comes from samples. Scrolls the whole file one notch at a time doing what
/// the run loop does per frame, then back up, enough times to sample.
#[test]
#[ignore = "performance measurement; run explicitly with --ignored --nocapture"]
fn bench_scroll_profile() {
    let path = std::env::var("RANO_PROFILE_FILE")
        .unwrap_or_else(|_| "/home/dead/Projects/letibot/letibot/crates/tui/src/app.rs".into());
    let p = Path::new(&path);
    if !p.exists() {
        eprintln!("{path} is not here; set RANO_PROFILE_FILE");
        return;
    }
    let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let t = Instant::now();
    let buf = Buffer::from_file(p).expect("read");
    let open = t.elapsed();
    let mut e = Editor::new(buf, config::Config::default());
    e.text_w = 120;
    e.text_h = 36;
    let mut terminal = crate::render::Buffer::empty(crate::render::Rect::new(0, 0, 120, 40));

    let t = Instant::now();
    e.ensure_wrap_prefix();
    e.ensure_highlight();
    ui::draw(&mut terminal, &e);
    let first = t.elapsed();

    let use_wheel = |e: &mut Editor| {
        let me = |kind| crate::term::MouseEvent {
            kind,
            x: 0,
            y: 0,
            mods: crate::term::Mods::NONE,
        };
        e.handle_mouse(me(crate::term::MouseKind::WheelDown))
    };

    let rows = e.bs().buf.row_count();
    let notches = (rows / 3) + 1;
    println!(
        "\nscrolling {} — {} bytes, {} rows, {notches} notches each way\n",
        path, size, rows
    );
    println!("  open (read+decode)   {}", ms(open.as_micros() as f64));
    println!("  first frame          {}", ms(first.as_micros() as f64));

    let mut down: Vec<u128> = Vec::new();
    let mut up: Vec<u128> = Vec::new();
    for pass in 0..3 {
        for _ in 0..notches {
            let t = Instant::now();
            use_wheel(&mut e);
            e.adjust_scroll(e.text_h);
            e.adjust_scroll_x();
            e.ensure_highlight();
            ui::draw(&mut terminal, &e);
            down.push(t.elapsed().as_nanos());
        }
        for _ in 0..notches {
            let t = Instant::now();
            e.handle_mouse(crate::term::MouseEvent {
                kind: crate::term::MouseKind::WheelUp,
                x: 0,
                y: 0,
                mods: crate::term::Mods::NONE,
            });
            e.adjust_scroll(e.text_h);
            e.adjust_scroll_x();
            e.ensure_highlight();
            ui::draw(&mut terminal, &e);
            up.push(t.elapsed().as_nanos());
        }
        eprintln!(
            "pass {pass}: down {} frames, up {} frames",
            down.len(),
            up.len()
        );
    }

    let report = |label: &str, v: &[u128]| {
        if v.is_empty() {
            return;
        }
        let mut s = v.to_vec();
        s.sort_unstable();
        let med = s[s.len() / 2] as f64 / 1e3;
        let p99 = s[(s.len() * 99 / 100).min(s.len() - 1)] as f64 / 1e3;
        let worst = s[s.len() - 1] as f64 / 1e3;
        println!(
            "  {label:<20} {:<12} p99 {:<12} worst {:<12} (n={})",
            ms(med),
            ms(p99),
            ms(worst),
            v.len()
        );
    };
    report("scroll down", &down);
    report("scroll up", &up);

    // The same scroll without the highlight, to separate the frame from the
    // window highlight it asked for.
    let mut no_hl: Vec<u128> = Vec::new();
    for _ in 0..notches.min(2_000) {
        let t = Instant::now();
        use_wheel(&mut e);
        e.adjust_scroll(e.text_h);
        e.adjust_scroll_x();
        ui::draw(&mut terminal, &e);
        no_hl.push(t.elapsed().as_nanos());
    }
    report("down, no highlight", &no_hl);

    // And the draw alone, on a settled screen: the floor.
    let mut draw_only: Vec<u128> = Vec::new();
    e.ensure_highlight();
    for _ in 0..notches.min(2_000) {
        let t = Instant::now();
        ui::draw(&mut terminal, &e);
        draw_only.push(t.elapsed().as_nanos());
    }
    report("draw alone", &draw_only);
    println!();
}

/// Regression test for the cliff a size threshold caused: a whole-document
/// highlight below it, a window above. Every column here must be the window, at
/// every size.
#[test]
#[ignore = "performance measurement; run explicitly with --ignored --nocapture"]
fn bench_threshold_cliff() {
    println!("\nhighlight cost either side of LARGE_BUFFER (2 MiB = 2,097,152)\n");
    println!(
        "{:<28} {:>10} {:>14} {:>16} {:>16}",
        "file", "size", "whole document", "per keystroke", "windowed"
    );
    println!("{}", "-".repeat(88));
    for (label, path) in [
        ("just under (2.09 MB)", "/tmp/ranoperf/under2mb.rs"),
        ("just over  (2.11 MB)", "/tmp/ranoperf/over2mb.rs"),
        ("big.rs (7 MB)", "/tmp/ranoperf/big.rs"),
    ] {
        let p = Path::new(path);
        if !p.exists() {
            continue;
        }
        let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let buf = Buffer::from_file(p).expect("read");
        let rows = buf.row_count();
        let mut e = Editor::new(buf.clone(), config::Config::default());
        e.text_w = 120;
        e.text_h = 36;

        let (t_whole, _) = time(3, || {
            e.bs_mut().hl.refresh(&buf);
        });
        // A keypress: the edit plus the frame's highlight.
        let (t_key, _) = time(5, || {
            e.handle_key(KeyEvent::new(KeyCode::Char('x'), Mods::NONE));
            e.ensure_highlight();
        });
        let (t_win, _) = time(3, || {
            let win = crate::syntax::Window::rows(rows / 2, rows / 2 + 80);
            e.bs_mut().hl.refresh_window(&buf, win);
        });
        println!(
            "{:<28} {:>10} {:>14} {:>16} {:>16}",
            label,
            human(size),
            ms(t_whole),
            ms(t_key),
            ms(t_win)
        );
    }
    println!("\n(no threshold: a keystroke takes the window at every size. The whole-document");
    println!(" column is `hl.refresh`, which only the export path and the tests call now.)");
    println!();
}

/// Load throughput: how fast rows arrive. The wrap table is extended from the
/// join, not rebuilt per batch, so this should be a small multiple of the raw
/// read.
#[test]
#[ignore = "performance measurement; run explicitly with --ignored --nocapture"]
fn bench_load_throughput() {
    let path =
        std::env::var("RANO_PROFILE_FILE").unwrap_or_else(|_| "/tmp/ranoperf/huge200.log".into());
    let p = Path::new(&path);
    if !p.exists() {
        eprintln!("{path} is not here; set RANO_PROFILE_FILE");
        return;
    }
    let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);

    // A raw read, for the ceiling.
    let t = Instant::now();
    let bytes = fs::read(p).expect("read");
    let raw = t.elapsed();
    let raw_bytes = bytes.len();
    drop(bytes);

    // The whole editor loop — adopt, highlight, extend the wrap table, draw —
    // what the run loop does while a file arrives.
    let t = Instant::now();
    let mut ed = Editor::new(Buffer::new(), config::Config::default());
    ed.text_w = 120;
    ed.text_h = 36;
    ed.start_load(p).expect("start load");
    let mut terminal = crate::render::Buffer::empty(crate::render::Rect::new(0, 0, 120, 40));
    let mut frames = 0usize;
    let deadline = Instant::now() + Duration::from_secs(120);
    while ed.loading() {
        assert!(Instant::now() < deadline, "load did not finish");
        ed.load_poll();
        ed.apply_startup_pos();
        ed.adjust_scroll(ed.text_h);
        ed.adjust_scroll_x();
        ed.ensure_highlight();
        ui::draw(&mut terminal, &ed);
        frames += 1;
    }
    let loaded = t.elapsed();
    let rows = ed.bs().buf.row_count();
    println!("\nload throughput — {path}\n");
    println!("  {:<28} {}", "file", human(size));
    println!("  {:<28} {}", "rows", rows);
    println!("  {:<28} {}", "raw fs::read", ms(raw.as_micros() as f64));
    println!(
        "  {:<28} {}  ({}k rows/s, {} frames)",
        "load + highlight + draw",
        ms(loaded.as_micros() as f64),
        rows as f64 / loaded.as_secs_f64() / 1000.0,
        frames
    );
    println!(
        "  {:<28} {:.1}x the read, {:.1} MB/s through the loop",
        "",
        loaded.as_secs_f64() / raw.as_secs_f64(),
        raw_bytes as f64 / 1e6 / loaded.as_secs_f64()
    );
    assert!(rows > 0, "the load produced nothing");
    println!();
}

/// VmRSS in KiB. The same read `bench_read` makes, so the two sets of figures are comparable.
fn rss_kib() -> u64 {
    let s = fs::read_to_string("/proc/self/status").unwrap_or_default();
    s.lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|rest| rest.trim().trim_end_matches(" kB").trim().parse().ok())
        .unwrap_or(0)
}

/// Where an open file's resident bytes go, per row, attributed to the structure that pays.
///
/// ```text
/// cargo test --lib -- --exact bench::resident_bytes_per_row --ignored --nocapture
/// ```
///
/// TODO.md carried "~54 B/row resident on short-line files. Suspect: the wrap table. Untested."
/// The table is 40 B/row of it, and the rest is not wrap: 32 B/row is the row's own `Vec<char>`
/// slot and its malloc header, and 32 B/row more is padding each row's character buffer picks up
/// because `Chars::size_hint` counts BYTES, so `from_text` collects a 22-character ASCII line into
/// capacity 28. Reading the file, the editor around it and the first frame's highlight all cost
/// about nothing per row.
///
/// Every cell is its OWN PROCESS: it builds one shape at one size and writes its VmRSS before
/// exiting, so nothing inside a child is freed and rebuilt and no allocator free list answers for
/// the heap. The two sizes of a row hold the same 11M and 44M CHARACTERS at one line length, so
/// the slope of RSS against row count is what a row costs, its characters included; `flat` is the
/// same characters in ONE allocation, which is content and nothing structural. Every figure below
/// is a difference of two shapes, so the process and its constant pages cancel and no absolute RSS
/// is trusted.
#[test]
#[ignore = "children allocate up to ~500 MiB each and must not run beside another memory test"]
fn resident_bytes_per_row() {
    use crate::encoding::Encoding;

    const SHAPE: &str = "RANO_RESIDENT_SHAPE";
    const ROWS: &str = "RANO_RESIDENT_ROWS";
    const LEN: &str = "RANO_RESIDENT_LEN";
    const OUT: &str = "RANO_RESIDENT_OUT";
    const PATH: &str = "RANO_RESIDENT_PATH";
    // The same characters, spread over 4x as many rows, at each of three line lengths.
    const CHARS: [usize; 2] = [11_000_000, 44_000_000];
    const LENS: [usize; 3] = [22, 220, 2200];
    const SHAPES: [&str; 6] = ["flat", "rows", "text_rows", "buffer", "noframe", "wrap"];

    /// `rows` lines of `len` characters and their newlines: the decoded String that `from_file`
    /// hands to `from_text`.
    fn text_of(rows: usize, len: usize) -> String {
        let line = "a".repeat(len);
        let mut text = String::with_capacity(rows * (len + 1));
        for _ in 0..rows {
            text.push_str(&line);
            text.push('\n');
        }
        text
    }

    /// `from_text`'s split with the row vector sized up front, and with the trailing empty piece
    /// dropped as `from_text` drops it. Same rows, same chunking: the only difference is whether
    /// the spine was reached by doubling, which is what this shape exists to price.
    fn split_presized(text: &str, rows: usize) -> crate::rows::Rows {
        let mut lines: Vec<Vec<char>> = Vec::with_capacity(rows + 1);
        lines.extend(text.split('\n').map(|l| l.chars().collect::<Vec<char>>()));
        if lines.len() > 1 && lines.last().is_some_and(Vec::is_empty) {
            lines.pop();
        }
        crate::rows::Rows::from_vec(lines)
    }

    /// The rows the way `Buffer::from_file` reaches them: a decoded String, then a `Split` of
    /// unknown length, so `collect` doubles the spine rather than sizing it.
    fn open(rows: usize, len: usize) -> Buffer {
        let text = text_of(rows, len);
        Buffer::from_text(&text, None, Encoding::Utf8)
    }

    if let Ok(shape) = std::env::var(SHAPE) {
        let rows: usize = std::env::var(ROWS).unwrap().parse().unwrap();
        let len: usize = std::env::var(LEN).unwrap().parse().unwrap();
        let kb = match shape.as_str() {
            // The floor: these characters, in one allocation. A row costs nothing here.
            "flat" => {
                let all = vec!['a'; rows * len];
                std::hint::black_box(&all);
                rss_kib()
            }
            // The row store as `Buffer` holds it, each row allocated at its exact size: over
            // `flat`, what a row costs before any of the read path is involved.
            "rows" => {
                let mut v: Vec<Vec<char>> = Vec::with_capacity(rows);
                for _ in 0..rows {
                    v.push(vec!['a'; len]);
                }
                let r = crate::rows::Rows::from_vec(v);
                std::hint::black_box(&r);
                rss_kib()
            }
            // The same rows reached through the same split, the String dropped first: over `rows`,
            // what `chars().collect()` leaves inside each row's buffer.
            "text_rows" => {
                let text = text_of(rows, len);
                let r = split_presized(&text, rows);
                drop(text);
                std::hint::black_box(&r);
                rss_kib()
            }
            // What `Buffer::from_text` really does with the same String.
            "buffer" => {
                let b = open(rows, len);
                std::hint::black_box(&b);
                rss_kib()
            }
            // An Editor over that buffer that never builds the table, so the figure after it is
            // the table alone rather than the editor plus the table.
            "noframe" => {
                let e = Editor::new(open(rows, len), config::Config::default());
                std::hint::black_box(&e);
                rss_kib()
            }
            // The same editor with the wrap table built, which is how the first frame leaves it.
            "wrap" => {
                let mut e = Editor::new(open(rows, len), config::Config::default());
                e.text_w = 120;
                e.text_h = 36;
                e.ensure_wrap_prefix();
                std::hint::black_box(&e);
                rss_kib()
            }
            // The real read path: `fs::read`, the decode, the split into rows.
            "file" => {
                let b = Buffer::from_file(Path::new(&std::env::var(PATH).unwrap()))
                    .expect("read the file");
                assert_eq!(b.row_count(), rows, "the file on disk");
                std::hint::black_box(&b);
                rss_kib()
            }
            // What `rano FILE` holds once the first frame is drawn: the table and a windowed
            // highlight. This is the figure a person feels.
            "open" => {
                let b = Buffer::from_file(Path::new(&std::env::var(PATH).unwrap()))
                    .expect("read the file");
                let mut e = Editor::new(b, config::Config::default());
                e.text_w = 120;
                e.text_h = 36;
                e.ensure_wrap_prefix();
                e.ensure_highlight();
                assert_eq!(e.bs().buf.row_count(), rows, "the file on disk");
                std::hint::black_box(&e);
                rss_kib()
            }
            other => panic!("unknown shape {other}"),
        };
        fs::write(std::env::var(OUT).unwrap(), kb.to_string()).expect("write the RSS");
        std::process::exit(0);
    }

    if rss_kib() == 0 {
        eprintln!("no /proc/self/status here, so there is nothing to measure");
        return;
    }
    let exe = std::env::current_exe().expect("my own path, to re-run one child");
    let dir = std::env::temp_dir().join(format!("rano-resident-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("a temp dir for the children's answers");
    // The files the two read-path shapes open, written once each by the parent.
    let file_of = |rows: usize, len: usize| -> PathBuf {
        let p = dir.join(format!("{rows}x{len}.txt"));
        if !p.exists() {
            fs::write(&p, text_of(rows, len).as_bytes()).expect("write the file to open");
        }
        p
    };
    let measure = |shape: &str, rows: usize, len: usize| -> u64 {
        let out = dir.join(format!("{shape}-{rows}-{len}.rss"));
        let _ = fs::remove_file(&out);
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("--exact")
            .arg("bench::resident_bytes_per_row")
            .arg("--ignored")
            .arg("--test-threads=1")
            .env(SHAPE, shape)
            .env(ROWS, rows.to_string())
            .env(LEN, len.to_string())
            .env(OUT, &out)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if shape == "file" || shape == "open" {
            cmd.env(PATH, file_of(rows, len));
        }
        assert!(
            cmd.status().expect("spawn a child").success(),
            "the {shape} child at {rows} rows of {len} did not finish"
        );
        let body = fs::read_to_string(&out)
            .unwrap_or_else(|e| panic!("no RSS from the {shape} child at {rows}x{len}: {e}"));
        body.trim().parse().expect("a KiB figure")
    };

    println!("\nresident bytes per row - one child per cell, VmRSS before it exits\n");
    println!(
        "{:<10} {:>5} {:>9} {:>11} {:>12} {:>9}",
        "shape", "len", "rows", "RSS", "RSS x4", "B/row"
    );
    println!("{}", "-".repeat(60));
    let mut slope: Vec<(&'static str, usize, f64)> = Vec::new();
    for (shape, len) in SHAPES
        .iter()
        .flat_map(|s| LENS.iter().map(move |l| (*s, *l)))
        .chain([("file", 22), ("open", 22)])
    {
        let (a, b) = (CHARS[0] / len, CHARS[1] / len);
        let (kb_a, kb_b) = (measure(shape, a, len), measure(shape, b, len));
        let per_row = (kb_b - kb_a) as f64 * 1024.0 / (b - a) as f64;
        println!(
            "{shape:<10} {len:>5} {a:>9} {:>11} {:>12} {:>9.1}",
            human(kb_a * 1024),
            human(kb_b * 1024),
            per_row,
        );
        slope.push((shape, len, per_row));
    }
    let _ = fs::remove_dir_all(&dir);
    let at = |shape: &str, len: usize| -> f64 {
        slope
            .iter()
            .find(|(s, l, _)| *s == shape && *l == len)
            .map(|(_, _, v)| *v)
            .expect("measured above")
    };

    // What each structure costs, at 22-character rows: each is one shape difference, and the
    // chain from `flat` to `open` is complete, so the parts add up to the total below.
    let per_char = at("flat", 22) / 22.0;
    let spine = at("rows", 22) - at("flat", 22);
    let oversized = at("text_rows", 22) - at("rows", 22);
    let doubling = at("buffer", 22) - at("text_rows", 22);
    let editor = at("noframe", 22) - at("buffer", 22);
    let wrap = at("wrap", 22) - at("noframe", 22);
    let read = at("file", 22) - at("buffer", 22);
    // `open` holds the wrap table too, so the highlight is what is left after the table.
    let highlight = at("open", 22) - at("file", 22) - wrap;
    let total = at("open", 22) - at("flat", 22);
    println!(
        "\n  {:<44} {:>7} B/row",
        "one character, in a single allocation", per_char
    );
    println!(
        "  {:<44} {:>7} B/row",
        "a row's slot and its malloc header", spine
    );
    println!(
        "  {:<44} {:>7} B/row",
        "rows sized by bytes, not by char count", oversized
    );
    println!(
        "  {:<44} {:>7} B/row",
        "from_text's doubling spine", doubling
    );
    println!("  {:<44} {:>7} B/row", "an Editor over the buffer", editor);
    println!("  {:<44} {:>7} B/row", "THE WRAP TABLE", wrap);
    println!(
        "  {:<44} {:>7} B/row",
        "fs::read and decode over from_text", read
    );
    println!(
        "  {:<44} {:>7} B/row",
        "the first frame's highlight", highlight
    );
    println!(
        "  {:<44} {:>7} B/row",
        "OPEN FILE, WRAP ON, OVER ITS CHARACTERS", total
    );
    println!();

    // Each control is pinned to a size in the source, so changing a structure moves this assert
    // rather than quietly moving what a file costs.
    assert!(
        (per_char - 4.0).abs() < 0.3,
        "a character in one allocation cost {per_char} bytes, not 4"
    );
    assert!(
        (spine - (std::mem::size_of::<Vec<char>>() as f64 + 8.0)).abs() < 4.0,
        "a row cost {spine} bytes over its own characters, not the {} of a Vec<char> slot plus \
         an 8-byte malloc header",
        std::mem::size_of::<Vec<char>>() + 8
    );
    assert!(
        (wrap - (std::mem::size_of::<usize>() + std::mem::size_of::<crate::RowWrap>()) as f64)
            .abs()
            < 4.0,
        "the wrap table cost {wrap} bytes a row, not the {} of a usize prefix plus a RowWrap",
        std::mem::size_of::<usize>() + std::mem::size_of::<crate::RowWrap>()
    );
    // The one surprise, and the reason a short-line file costs more than its rows: a row's buffer
    // is sized by the line's BYTE length, so an ASCII row carries a quarter of its own payload
    // again in padding. `doubling` says the spine is not the cause - one large allocation either
    // way - so sizing the row vector up front would buy nothing here.
    assert!(
        (oversized - 32.0).abs() < 8.0,
        "rows collected out of a &str cost {oversized} bytes a row over rows built at an exact \
         capacity, not the 32 of a 128-byte chunk where 96 would have done"
    );
    assert!(
        doubling.abs() < 8.0,
        "from_text's doubling spine cost {doubling} bytes a row"
    );
    // `ensure_wrap_prefix` returns at once when wrap is off, so an editor that never builds the
    // table pays nothing per row; and the highlight grid is a viewport, not a document.
    assert!(
        editor.abs() < 8.0,
        "an Editor cost {editor} bytes a row over its buffer, so something in it scales with rows"
    );
    assert!(
        highlight.abs() < 8.0,
        "the first frame cost {highlight} bytes a row: the highlight grid is windowed, so it must \
         not scale with rows"
    );
    assert!(
        read.abs() < 12.0,
        "reading from disk cost {read} bytes a row over the same text handed over in memory"
    );
    assert!(
        (total - (spine + oversized + doubling + editor + wrap + read + highlight)).abs() < 3.0,
        "the parts add to {} but an open file costs {total} bytes a row over its characters",
        spine + oversized + doubling + editor + wrap + read + highlight
    );
}

/// The sizes the measurement above attributes an open file's bytes to, pinned where a change to
/// one of them is a change to that cost. `resident_bytes_per_row` is `#[ignore]`d, so this is the
/// guard that runs in the suite: the wrap table is one `usize` prefix plus one `RowWrap` per row,
/// and a plain row pays all of it and holds nothing extra, because the table is not sparse.
#[test]
fn the_wrap_table_costs_one_rowwrap_and_a_prefix_per_row() {
    assert_eq!(std::mem::size_of::<usize>(), 8);
    assert_eq!(std::mem::size_of::<Vec<char>>(), 24);
    assert_eq!(std::mem::size_of::<crate::RowWrap>(), 32);

    let mut text = String::new();
    for i in 0..2_000 {
        text.push_str(&format!("line {i} of a plain file\n"));
    }
    let mut e = Editor::new(
        Buffer::from_text(&text, None, crate::encoding::Encoding::Utf8),
        config::Config::default(),
    );
    e.text_w = 120;
    e.text_h = 36;
    e.ensure_wrap_prefix();
    let bs = e.bs();
    let rows = bs.buf.row_count();
    assert_eq!(bs.wrap_rows.len(), rows);
    assert_eq!(bs.wrap_prefix.len(), rows + 1);
    assert!(
        bs.wrap_rows.iter().all(|w| w.segs.is_none()),
        "a plain row should need no segment vector"
    );
}

/// TODO.md carried "`indent_unit` walks every row on Enter/Tab/Backspace, ~13 ms at 2.6M rows".
/// The row store now keeps a leading-width summary per chunk, so the answer is a fold over the
/// chunks, plus one chunk's re-read when a row has changed. This prices both at the size TODO.md
/// names, on buffers with four- and eight-space runs: GCD 4, which is the walk's worst case
/// because it never reaches its floor of 1 and stops early.
///
/// ```text
/// cargo test --release --lib -- --exact bench::indent_detection_cost --ignored --nocapture
/// ```
#[test]
#[ignore = "builds a 2.6M-row buffer and measures it; run explicitly with --ignored --nocapture"]
fn indent_detection_cost() {
    use crate::config::{detect_indent, detect_indent_walk};
    use std::time::Instant;

    const ROWS: usize = 2_600_000;

    /// The least of five samples, in milliseconds: contention only ever makes one slower, so the
    /// smallest is the one closest to what the code costs.
    fn least_ms(mut f: impl FnMut()) -> f64 {
        let mut best = f64::INFINITY;
        for _ in 0..5 {
            let t = Instant::now();
            f();
            best = best.min(t.elapsed().as_secs_f64() * 1e3);
        }
        best
    }

    let mut lines: Vec<Vec<char>> = Vec::with_capacity(ROWS);
    for i in 0..ROWS {
        let n = if i % 2 == 0 { 4 } else { 8 };
        let mut row = vec![' '; n];
        row.extend("let x = 1;".chars());
        lines.push(row);
    }
    let mut buf = Buffer::new();
    buf.set_rows(lines);

    let (cold_answer, cold) = {
        let t = Instant::now();
        let answer = detect_indent(&buf);
        (answer, t.elapsed().as_secs_f64() * 1e3)
    };
    let walk = least_ms(|| {
        std::hint::black_box(detect_indent_walk(&buf));
    });
    let warm = least_ms(|| {
        std::hint::black_box(detect_indent(&buf));
    });
    // The keystroke: a row changes, so the chunk it lives in is summarised again before the fold.
    let edited = least_ms(|| {
        buf.row_mut(ROWS / 2)[0] = ' ';
        std::hint::black_box(detect_indent(&buf));
    });
    let rows = buf.row_count();
    let chunks = rows.div_ceil(crate::rows::CHUNK);

    println!("\ndetecting the indent unit at {rows} rows, {chunks} chunks ({cold_answer:?})");
    println!("  every row, the walk it used to do      {walk:9.3} ms");
    println!("  the chunk summaries, warm              {warm:9.3} ms");
    println!("  one row edited, then the summaries     {edited:9.3} ms");
    println!("  the very first scan, nothing cached    {cold:9.3} ms");
    println!(
        "  {:.0}x for reading summaries, {:.0}x for a keystroke",
        walk / warm,
        walk / edited
    );
    println!();
}

/// The visual-row table's three costs at 2.6M rows, each beside the shape the tree gives it as a
/// `WrapPrefix`: the summed `Vec` it replaced is kept here, so the before is measured on the same
/// buffer in the same process. The row measuring (`row_wrap_of_line`) is untouched by the tree, so
/// only the table's own arithmetic is timed.
#[test]
#[ignore = "performance measurement; run explicitly with --ignored --nocapture"]
fn wrap_table_cost() {
    /// The table this replaced: one `usize` per row, summed left to right.
    fn build_vec(segs: &[usize]) -> Vec<usize> {
        let mut prefix = Vec::with_capacity(segs.len() + 1);
        prefix.push(0);
        for s in segs {
            prefix.push(*prefix.last().unwrap() + s);
        }
        prefix
    }

    /// `ensure_wrap_prefix`'s one-edited-row path before the tree: re-sum from the edited row to
    /// the end, reading each row's own text for a simple row's width.
    fn resum(
        prefix: &mut [usize],
        wrap_rows: &[crate::RowWrap],
        buf: &Buffer,
        vw: usize,
        row: usize,
    ) {
        for i in row..wrap_rows.len() {
            let segs = match &wrap_rows[i].segs {
                Some(s) => s.len(),
                None => buf.row(i).len().div_ceil(vw).max(1),
            };
            prefix[i + 1] = prefix[i] + segs;
        }
    }

    /// The least of five samples: contention only ever makes a sample slower.
    fn least<F: FnMut()>(mut f: F) -> u128 {
        let mut best = u128::MAX;
        for _ in 0..5 {
            let t = Instant::now();
            f();
            best = best.min(t.elapsed().as_nanos());
        }
        best
    }

    const ROWS: usize = 2_600_000;
    // Short lines, and a long one every seventh row, so the table is not a table of ones.
    let text: String = (0..ROWS)
        .map(|i| {
            let body = if i % 7 == 0 {
                "y".repeat(200)
            } else {
                "x".repeat(i % 40)
            };
            format!("line {i} {body}\n")
        })
        .collect();
    let mut e = Editor::new(
        Buffer::from_text(&text, None, crate::encoding::Encoding::Utf8),
        config::Config::default(),
    );
    e.text_w = 120;
    e.text_h = 36;
    e.show_line_numbers = false;
    e.ensure_wrap_prefix();
    let vw = e.view_w();
    let rows = e.bs().buf.row_count();
    assert_eq!(rows, ROWS, "the fixture");
    let segs: Vec<usize> = e
        .bs()
        .wrap_rows
        .iter()
        .map(|w| match &w.segs {
            Some(s) => s.len(),
            None => w.w.div_ceil(vw).max(1),
        })
        .collect();
    let mut tree = crate::WrapPrefix::default();
    tree.rebuild(segs.iter().copied());
    let mut prefix = build_vec(&segs);
    assert!(segs.iter().any(|s| *s > 1), "some rows wrap");

    // One row edited, mid-document, which is what a keystroke costs the table.
    let row = rows / 2;
    let t_resum = least(|| {
        resum(&mut prefix, &e.bs().wrap_rows, &e.bs().buf, vw, row);
        std::hint::black_box(&prefix);
    });
    let t_set = least(|| {
        tree.set(row, 1 + segs[row] % 3);
        std::hint::black_box(&tree);
    });
    tree.set(row, segs[row]);
    assert_eq!(tree.snapshot(), build_vec(&segs), "the set paths agree");

    // The whole one-row path through the editor, measuring the row included.
    let t_editor = least(|| {
        let bs = e.bs_mut();
        bs.edit_gen = bs.edit_gen.wrapping_add(1);
        bs.wrap_edit = Some(crate::WrapEdit::row(row));
        e.ensure_wrap_prefix();
        std::hint::black_box(e.bs().wrap_prefix.total());
    });

    // The full rebuild of the table alone, from the same segment counts.
    let t_full_vec = least(|| {
        std::hint::black_box(build_vec(&segs));
    });
    let t_full_tree = least(|| {
        tree.rebuild(segs.iter().copied());
        std::hint::black_box(&tree);
    });
    // And the whole full-rebuild path through the editor, measuring every row included: the
    // figure a person pays after a paste or any edit that cannot name its rows.
    let t_full_editor = least(|| {
        let bs = e.bs_mut();
        bs.edit_gen = bs.edit_gen.wrapping_add(1);
        bs.wrap_edit = None;
        bs.wrap_lines = 0;
        e.ensure_wrap_prefix();
        std::hint::black_box(e.bs().wrap_prefix.total());
    });

    // An append: the last 10,000 rows arriving, the loader's path.
    let tail = &segs[rows - 10_000..];
    let mut vec_table = prefix.clone();
    let t_append_vec = least(|| {
        vec_table.truncate(rows - 10_000 + 1);
        for s in tail {
            vec_table.push(*vec_table.last().unwrap() + s);
        }
        std::hint::black_box(&vec_table);
    });
    let t_append_tree = least(|| {
        tree.truncate(rows - 10_000);
        for s in tail {
            tree.push(*s);
        }
        std::hint::black_box(&tree);
    });

    let ms = |ns: u128| ns as f64 / 1e6;
    println!("\nwrap table — {rows} rows, view width {vw}\n");
    println!(
        "{:<44} {:>10}",
        "one row edited, the re-sum it was",
        ms(t_resum)
    );
    println!("{:<44} {:>10}", "one row edited, the tree", ms(t_set));
    println!(
        "{:<44} {:>10}",
        "one row edited, whole editor path",
        ms(t_editor)
    );
    println!("{:<44} {:>10}", "full rebuild, summed Vec", ms(t_full_vec));
    println!("{:<44} {:>10}", "full rebuild, the tree", ms(t_full_tree));
    println!(
        "{:<44} {:>10}",
        "10,000 appended, summed Vec",
        ms(t_append_vec)
    );
    println!(
        "{:<44} {:>10}",
        "10,000 appended, the tree",
        ms(t_append_tree)
    );
    println!(
        "{:<44} {:>10}",
        "full rebuild, whole editor path",
        ms(t_full_editor)
    );
    println!();
    println!(
        "{:<44} {:>10.1}x",
        "one edited row, summed / tree",
        ms(t_resum) / ms(t_set).max(f64::MIN_POSITIVE)
    );
    // The answers must still agree, or the numbers above are about different tables.
    assert_eq!(tree.snapshot(), vec_table, "the append paths agree");
}

/// TODO.md carried "a wrap table updated per row: `newline` and other unnamed edits rebuild every
/// row". At 2.6M rows this prices Enter and the Backspace that joins two rows through the editor,
/// splits that cost into the row measuring and the tree's own arithmetic, and counts the rows a
/// newline really changes - the rebuild throws away 2.6M measurements to replace two.
///
/// ```text
/// cargo test --release --lib -- --exact bench::wrap_row_change_cost --ignored --nocapture
/// ```
#[test]
#[ignore = "builds a 2.6M-row buffer and measures it; run explicitly with --ignored --nocapture"]
fn wrap_row_change_cost() {
    use crate::buffer::Pos;

    /// The least of five samples: contention only ever makes a sample slower.
    fn least<F: FnMut()>(mut f: F) -> u128 {
        let mut best = u128::MAX;
        for _ in 0..5 {
            let t = Instant::now();
            f();
            best = best.min(t.elapsed().as_nanos());
        }
        best
    }

    /// What `ensure_wrap_prefix` asks of a row, without reading its text again.
    fn segs_of(row_wrap: &crate::RowWrap, vw: usize) -> usize {
        match &row_wrap.segs {
            Some(s) => s.len(),
            None => row_wrap.w.div_ceil(vw).max(1),
        }
    }

    const ROWS: usize = 2_600_000;
    // Short lines, and a long one every seventh row, so the table is not a table of ones.
    let text: String = (0..ROWS)
        .map(|i| {
            let body = if i % 7 == 0 {
                "y".repeat(200)
            } else {
                "x".repeat(i % 40)
            };
            format!("line {i} {body}\n")
        })
        .collect();
    let mut e = Editor::new(
        Buffer::from_text(&text, None, crate::encoding::Encoding::Utf8),
        config::Config::default(),
    );
    e.text_w = 120;
    e.text_h = 36;
    e.show_line_numbers = false;
    e.ensure_wrap_prefix();
    let vw = e.view_w();
    let rows = e.bs().buf.row_count();
    assert_eq!(rows, ROWS, "the fixture");
    let at = rows / 2;
    // Mid-row, so the split makes two rows of ordinary length.
    let col = (e.bs().buf.row(at).len() / 2).max(1);

    // The table as it stands, before any edit: what a shift has to reproduce.
    let old_rows = e.bs().wrap_rows.clone();

    // One newline, alone, for the shape: every row but the split one keeps its geometry and
    // moves down by one.
    e.bs_mut().cursor = Pos { row: at, col };
    e.newline();
    e.ensure_wrap_prefix();
    let after_newline = e.bs().wrap_rows.clone();
    let after_newline_prefix = e.bs().wrap_prefix.snapshot();
    let split_at = at;
    let unchanged_above = old_rows[..split_at] == after_newline[..split_at];
    let shifted_tail_agrees = old_rows[split_at + 1..] == after_newline[split_at + 2..];

    // The keystroke: a newline, then the frame's table work, which is the whole of what Enter
    // costs the table. A row of its own, so the five samples do not split one another.
    let timed_at = at + 500_000;
    let timed_col = (e.bs().buf.row(timed_at).len() / 2).max(1);
    let t_newline = least(|| {
        e.bs_mut().cursor = Pos {
            row: timed_at,
            col: timed_col,
        };
        e.newline();
        e.ensure_wrap_prefix();
        std::hint::black_box(e.bs().wrap_prefix.total());
    });
    // The join: Backspace at column 0 of a row, which is two rows becoming one. Distinct rows
    // per sample, so every sample joins two rows nobody has joined before.
    let mut joins = (1..=6).map(|k| at + k * 1000).collect::<Vec<usize>>();
    let t_join = least(|| {
        let row = joins.pop().unwrap_or(at);
        e.bs_mut().cursor = Pos { row, col: 0 };
        e.backspace();
        e.ensure_wrap_prefix();
        std::hint::black_box(e.bs().wrap_prefix.total());
    });

    // The two ways of pricing the rebuild: the row measuring alone, and the tree's arithmetic.
    let t_measure = least(|| {
        std::hint::black_box(e.wrap_prefix_reference());
    });
    let segs = after_newline
        .iter()
        .map(|w| segs_of(w, vw))
        .collect::<Vec<usize>>();
    let mut tree = crate::WrapPrefix::default();
    let t_tree = least(|| {
        tree.rebuild(segs.iter().copied());
        std::hint::black_box(tree.total());
    });

    // The shape a fix would take: move the rows once, then rebuild the tree from the geometry
    // the table already holds, which reads no row's text.
    let mut scratch_rows = old_rows.clone();
    let fresh = (
        crate::RowWrap { segs: None, w: 20 },
        crate::RowWrap { segs: None, w: 7 },
    );
    let t_splice = least(|| {
        scratch_rows.splice(split_at..split_at + 1, [fresh.0.clone(), fresh.1.clone()]);
        tree.rebuild(scratch_rows.iter().map(|w| segs_of(w, vw)));
        std::hint::black_box(tree.total());
    });
    assert!(
        unchanged_above,
        "a newline changed the geometry of a row above the split"
    );
    assert!(
        shifted_tail_agrees,
        "a newline changed the geometry of a row below the split"
    );
    // The splice really does answer what the rebuild answered, on the real split rows.
    let mut spliced = old_rows.clone();
    let split = [
        after_newline[split_at].clone(),
        after_newline[split_at + 1].clone(),
    ];
    spliced.splice(split_at..split_at + 1, split);
    let mut check = crate::WrapPrefix::default();
    check.rebuild(spliced.iter().map(|w| segs_of(w, vw)));
    assert_eq!(
        check.snapshot(),
        after_newline_prefix,
        "the splice path answers what the full rebuild answers"
    );

    let ms = |ns: u128| ns as f64 / 1e6;
    println!("\nwrap table after a row-count change - {rows} rows, view width {vw}\n");
    println!(
        "{:<48} {:>10.3}",
        "newline, whole editor path",
        ms(t_newline)
    );
    println!("{:<48} {:>10.3}", "backspace joining two rows", ms(t_join));
    println!(
        "{:<48} {:>10.3}",
        "  ... measuring every row alone",
        ms(t_measure)
    );
    println!(
        "{:<48} {:>10.3}",
        "  ... the tree's rebuild alone",
        ms(t_tree)
    );
    println!(
        "{:<48} {:>10.3}",
        "the splice path: move the tail, rebuild",
        ms(t_splice)
    );
    println!(
        "{:<48} {:>10.3}x",
        "newline / the splice path",
        ms(t_newline) / ms(t_splice).max(f64::MIN_POSITIVE)
    );
    println!(
        "\na newline measured two rows of {}; the {} above it and the {} below kept theirs",
        after_newline.len(),
        split_at,
        after_newline.len() - split_at - 2
    );
    println!();
}

/// TODO.md carried "the wrap table from the index for narrow rows". What a row costs the table
/// depends on what is in it: a row of one-column characters answers by arithmetic, and a row with
/// a tab, a combining mark or a wide glyph is walked as clusters. This prices both on three
/// 2.6M-row buffers of the same geometry, one per content, through the ASCII-only rule and
/// through the widened one - so the two numbers come from one process, as `wrap_table_cost` does.
///
/// ```text
/// cargo test --release --lib -- --exact bench::wrap_measure_cost_by_content --ignored --nocapture
/// ```
#[test]
#[ignore = "builds three 2.6M-row buffers and measures them; run explicitly with --ignored --nocapture"]
fn wrap_measure_cost_by_content() {
    /// The least of five samples: contention only ever makes a sample slower.
    fn least<F: FnMut()>(mut f: F) -> u128 {
        let mut best = u128::MAX;
        for _ in 0..5 {
            let t = Instant::now();
            f();
            best = best.min(t.elapsed().as_nanos());
        }
        best
    }

    /// `wrap_prefix_reference` with the simplicity rule as a parameter: `ascii_only` is the rule
    /// that shipped (ASCII and no tab), the other is the tree's. Everything after the rule is the
    /// same either way, so the difference between the two columns is the rule alone.
    fn measure(buf: &Buffer, vw: usize, tw: usize, ascii_only: bool) -> (Vec<usize>, usize, usize) {
        let mut prefix = Vec::with_capacity(buf.row_count() + 1);
        prefix.push(0);
        let mut affine = 0;
        let mut widths = 0usize;
        for line in buf.rows() {
            let simple = if ascii_only {
                line.iter().all(|&c| c.is_ascii() && c != '\t')
            } else {
                width::is_simple(line)
            };
            let segs = if simple {
                affine += 1;
                line.len().div_ceil(vw).max(1)
            } else {
                // `row_wrap_of_line` also stores the row's display width, which is a second
                // cluster walk: price it, or the rows that walk look cheaper than they are.
                widths = widths.wrapping_add(width::width(line, tw));
                width::segments(line, tw, vw).len()
            };
            prefix.push(*prefix.last().unwrap() + segs);
        }
        std::hint::black_box(widths);
        (prefix, affine, widths)
    }

    const ROWS: usize = 2_600_000;
    // The same geometry in every fixture: short lines, one long row in seven. Only the characters
    // change, so the three rows of the table measure the content and nothing else.
    let shapes = [
        ("ASCII", 'x', 'y'),
        ("narrow, one column, non-ASCII", 'é', 'è'),
        ("wide, two columns", '中', '文'),
    ];
    let ms = |ns: u128| ns as f64 / 1e6;
    println!("\nthe wrap table's row measuring at {ROWS} rows, view width 120\n");
    println!(
        "{:<34} {:>10} {:>10} {:>8} {:>6} {:>6}",
        "content", "shipped ms", "widened ms", "change", "arith", "arith"
    );
    println!(
        "{:<34} {:>10} {:>10} {:>8} {:>6} {:>6}",
        "", "", "", "w / s", "shipped", "widened"
    );
    for (label, short, long) in shapes {
        let text: String = (0..ROWS)
            .map(|i| {
                let body = if i % 7 == 0 {
                    long.to_string().repeat(200)
                } else {
                    short.to_string().repeat(i % 40)
                };
                format!("line {i} {body}\n")
            })
            .collect();
        let mut e = Editor::new(
            Buffer::from_text(&text, None, crate::encoding::Encoding::Utf8),
            config::Config::default(),
        );
        e.text_w = 120;
        e.text_h = 36;
        e.show_line_numbers = false;
        e.ensure_wrap_prefix();
        let vw = e.view_w();
        let tw = e.tab_width.max(1);
        assert_eq!(e.bs().buf.row_count(), ROWS, "{label}: the fixture");
        let buf = &e.bs().buf;
        let (shipped, affine_shipped, _) = measure(buf, vw, tw, true);
        let (widened, affine, _) = measure(buf, vw, tw, false);
        // The tree's own measuring, which is what the widened column must be a price for.
        assert_eq!(
            widened,
            e.wrap_prefix_reference(),
            "{label}: the copy above must measure what the tree measures"
        );
        // The two rules may disagree about which rows need measuring; they must never disagree
        // about how many visual rows a row has, and that is what the change rests on.
        assert_eq!(
            shipped, widened,
            "{label}: the two rules must measure the same table"
        );
        // What the widened rule does with these rows, held to the definition of "one column and
        // no tab" rather than to a count. These fixtures carry no control character, which the
        // affine path has always counted as a column.
        let blocked = buf
            .rows()
            .filter(|r| r.iter().any(|&c| c == '\t' || width::char_width(c) != 1))
            .count();
        assert_eq!(
            affine + blocked,
            ROWS,
            "{label}: the rows the arithmetic path refused"
        );
        let t_shipped = least(|| {
            std::hint::black_box(measure(buf, vw, tw, true).0);
        });
        let t_widened = least(|| {
            std::hint::black_box(measure(buf, vw, tw, false).0);
        });
        println!(
            "{:<34} {:>9.3} {:>10.3} {:>7.2}x {:>6} {:>7}",
            label,
            ms(t_shipped),
            ms(t_widened),
            ms(t_widened) / ms(t_shipped).max(f64::MIN_POSITIVE),
            affine_shipped,
            affine
        );
    }
    println!();
}
