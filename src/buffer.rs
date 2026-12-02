use crate::encoding::{self, Encoding, Scope};
use crate::rows::Rows;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// What the file looked like on disk when this buffer last read or wrote it: a save compares it
/// with the file now, and asks first when they differ.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DiskStamp {
    pub mtime: Option<SystemTime>,
    pub len: u64,
}

impl DiskStamp {
    /// The stamp of `path` now; `None` when it cannot be read, which a save treats as a change.
    pub fn of(path: &Path) -> Option<Self> {
        let m = fs::metadata(path).ok()?;
        Some(Self {
            mtime: m.modified().ok(),
            len: m.len(),
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Pos {
    pub row: usize,
    pub col: usize,
}

#[derive(Debug, Clone)]
pub struct Buffer {
    /// The rows, in chunks: a structural edit shifts one chunk, not every row below it. Private
    /// so every read goes through the methods below.
    lines: Rows,
    pub name: Option<PathBuf>,
    pub modified: bool,
    pub crlf: bool,
    /// How the bytes map to these characters, carried so a save writes the file back as found.
    pub encoding: Encoding,
    /// Not text: a NUL in its first [`crate::encoding::BINARY_PROBE`] bytes. Such a buffer is
    /// read-only — a save would corrupt it.
    pub binary: bool,
    /// The file as it was when last read or written; `None` for a buffer that never was.
    pub disk: Option<DiskStamp>,
}

impl Buffer {
    pub fn new() -> Self {
        Self {
            lines: Rows::from_vec(vec![Vec::new()]),
            name: None,
            modified: false,
            crlf: false,
            encoding: Encoding::Utf8,
            binary: false,
            disk: None,
        }
    }
}

impl Default for Buffer {
    fn default() -> Self {
        Self::new()
    }
}

impl Buffer {
    /// Read `path`, detecting its encoding: a UTF-16 or windows-1252 file opens at all, and a
    /// UTF-8 BOM is stripped.
    pub fn from_file(path: &std::path::Path) -> std::io::Result<Self> {
        // Stamped BEFORE the read: a write landing during it then shows as a change, which
        // errs toward asking.
        let disk = DiskStamp::of(path);
        let bytes = fs::read(path)?;
        let encoding = encoding::detect(&bytes, Scope::Whole);
        let text = encoding::decode(&bytes, encoding)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let mut b = Self::from_text(&text, Some(path.to_path_buf()), encoding);
        b.disk = disk;
        // From the BYTES: a binary decodes to something, and that something must never be
        // written back.
        b.binary = encoding::is_binary(&bytes);
        Ok(b)
    }

    /// A buffer over already-decoded text: the rows, the CRLF decision and the one-row invariant.
    pub fn from_text(text: &str, name: Option<PathBuf>, encoding: Encoding) -> Self {
        // Detect CRLF before `str::lines()` strips the \r.
        let crlf = text.contains("\r\n");
        let mut lines: Vec<Vec<char>> = text
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l).chars().collect())
            .collect();
        // `split` gives a trailing empty piece for a final newline; drop it, then apply the
        // invariant.
        if lines.len() > 1 && lines.last().is_some_and(Vec::is_empty) {
            lines.pop();
        }
        if lines.is_empty() {
            lines.push(Vec::new());
        }
        Self {
            lines: Rows::from_vec(lines),
            name,
            modified: false,
            crlf,
            encoding,
            binary: false,
            disk: None,
        }
    }

    pub fn line_len(&self, row: usize) -> usize {
        self.lines.get(row).map_or(0, |l| l.len())
    }

    pub fn row_count(&self) -> usize {
        self.lines.len()
    }

    pub fn rows_is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    // Every read goes through these, so the store can change without touching
    // callers.

    /// Row `r`; panics out of range, like the `lines[r]` it replaced.
    pub fn row(&self, r: usize) -> &Vec<char> {
        &self.lines[r]
    }

    /// Row `r` if it exists.
    pub fn row_opt(&self, r: usize) -> Option<&Vec<char>> {
        self.lines.get(r)
    }

    /// Row `r` for writing; panics out of range, as `lines[r] = …` did. Taking the borrow is
    /// itself the edit the row store notices, so nothing that writes through this has to say so.
    pub fn row_mut(&mut self, r: usize) -> &mut Vec<char> {
        &mut self.lines[r]
    }

    /// All rows, in order.
    pub fn rows(&self) -> impl Iterator<Item = &Vec<char>> {
        self.lines.iter()
    }

    /// What the rows say about indentation, in `O(chunks)`: the row store keeps the leading widths
    /// of each chunk, so an edit costs one chunk to re-read and not the file. See
    /// [`crate::rows::Rows::indent_scan`].
    pub fn indent_scan(&self) -> crate::rows::IndentScan {
        self.lines.indent_scan()
    }

    /// Rows re-summarised by the indent scan so far. Test-only: how a test tells a scan that read
    /// the chunk summaries from one that walked the file.
    #[cfg(test)]
    pub(crate) fn resummarised_rows(&self) -> usize {
        self.lines.resummarised_rows()
    }

    /// A copy of rows `[a, b)`: the rows live in chunks, so there is nothing to lend out.
    pub fn rows_range(&self, a: usize, b: usize) -> Vec<Vec<char>> {
        self.lines.range(a, b)
    }

    /// Every row, as a flat `Vec`, for callers that want the whole document.
    pub fn rows_vec(&self) -> Vec<Vec<char>> {
        self.lines.to_vec()
    }

    /// Sort rows `[a, b)` by a key built once per row: a chunked store cannot lend out a
    /// `&mut [Vec<char>]`, and a comparator that builds a key pays for it per comparison.
    pub fn sort_rows_keyed<K, F>(&mut self, a: usize, b: usize, key: F)
    where
        K: Ord,
        F: FnMut(&Vec<char>) -> K,
    {
        self.lines.sort_range_keyed(a, b, key);
    }

    /// Replace row `r`. Out of range is a no-op, like every other row operation here.
    pub fn set_row(&mut self, r: usize, chars: Vec<char>) {
        if r < self.lines.len() {
            self.lines[r] = chars;
        }
    }

    /// Insert `chars` as a new row `at`, clamped to the end.
    pub fn insert_row(&mut self, at: usize, chars: Vec<char>) {
        self.lines.insert(at.min(self.lines.len()), chars);
    }

    /// Append `chars` as the last row.
    pub fn push_row(&mut self, chars: Vec<char>) {
        self.lines.push(chars);
    }

    /// Append every row of `rows`, leaving it empty — `Vec::append`'s contract.
    pub fn append_rows(&mut self, rows: &mut Vec<Vec<char>>) {
        self.lines.append(rows);
    }

    /// Append every row of `rows`.
    pub fn extend_rows(&mut self, rows: impl IntoIterator<Item = Vec<char>>) {
        self.lines.extend(rows);
    }

    /// Replace rows `[start, end)` with `items`; explicit bounds, since callers use both forms.
    pub fn splice_rows<I>(&mut self, start: usize, end: usize, items: I)
    where
        I: IntoIterator<Item = Vec<char>>,
    {
        self.lines.splice(start, end, items);
    }

    /// Drop every row. The buffer is momentarily invalid; callers refill it in the same breath.
    pub fn clear_rows(&mut self) {
        self.lines.clear();
    }

    /// Take the rows out, leaving this buffer empty.
    pub fn take_rows(&mut self) -> Vec<Vec<char>> {
        self.lines.to_vec()
    }

    /// Replace every row outright.
    pub fn set_rows(&mut self, rows: Vec<Vec<char>>) {
        self.lines = Rows::from_vec(rows);
    }

    /// Remove row `r`, returning it (empty when out of range).
    pub fn remove_row(&mut self, r: usize) -> Vec<char> {
        if r < self.lines.len() {
            self.lines.remove(r)
        } else {
            Vec::new()
        }
    }

    /// A copy of every row — the escape hatch for the O(document) callers.
    pub fn to_lines(&self) -> Vec<Vec<char>> {
        self.lines.to_vec()
    }

    pub fn clamp(&self, p: Pos) -> Pos {
        let row = p.row.min(self.row_count().saturating_sub(1));
        let col = p.col.min(self.line_len(row));
        Pos { row, col }
    }

    /// Whether this buffer holds at least `cap` bytes, stopping as soon as known: a predicate,
    /// since the exact size needs a pass over every line.
    pub fn is_at_least(&self, cap: usize) -> bool {
        let mut n = 0usize;
        for l in self.lines.iter() {
            // +1 for the newline `text()` puts after each line.
            n += l.len() + 1;
            if n >= cap {
                return true;
            }
        }
        false
    }

    pub fn text(&self) -> String {
        let joined: String = self
            .lines
            .iter()
            .map(|l| l.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        if let Some(last) = self.lines.last()
            && !last.is_empty()
        {
            return joined + "\n";
        }
        joined
    }

    /// text() but with CRLF line endings when the file was CRLF (save path).
    pub fn file_text(&self) -> String {
        if !self.crlf {
            return self.text();
        }
        let joined: String = self
            .lines
            .iter()
            .map(|l| l.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join("\r\n");
        if let Some(last) = self.lines.last()
            && !last.is_empty()
        {
            return joined + "\r\n";
        }
        joined
    }

    /// The file's bytes: `file_text` in the buffer's own encoding, BOM included. A character
    /// the encoding cannot represent is an error — a silent replacement is data loss.
    pub fn file_bytes(&self) -> Result<Vec<u8>, String> {
        encoding::encode(&self.file_text(), self.encoding)
    }

    /// The file's bytes, when they are byte for byte what [`Buffer::text`] would rebuild: the
    /// answer for a whole-document reader that would otherwise pay a pass over every character
    /// to re-encode a document nobody changed. `None` means no such copy is to be had.
    pub fn pristine_bytes(&self) -> Option<Vec<u8>> {
        // An edit makes the rows the truth rather than the file. CRLF, and every encoding but
        // plain UTF-8, map bytes to characters differently than `text` does, so their bytes are
        // not the document even when nobody has touched anything.
        if self.modified || self.crlf || self.encoding != Encoding::Utf8 {
            return None;
        }
        let path = self.name.as_deref()?;
        // `disk` is `None` for a buffer that never was a file, and a stamp that no longer matches
        // is a file someone else wrote since.
        let stamp = self.disk?;
        if DiskStamp::of(path) != Some(stamp) {
            return None;
        }
        // Room for the newline `text` gives a document that has none, so putting it back cannot
        // copy the file just read.
        let mut file = fs::File::open(path).ok()?;
        let mut bytes = Vec::with_capacity(file.metadata().ok()?.len() as usize + 1);
        file.read_to_end(&mut bytes).ok()?;
        // A write landing while the read ran left bytes that are the stamp's and the buffer's
        // neither.
        if DiskStamp::of(path) != Some(stamp) {
            return None;
        }
        // A docker log is unwrapped on the way in - `loader` sets `docker` from this same test and
        // puts the container's text in the rows - so its file bytes are not the document even
        // though the stamp, the row count and the ending all agree.
        if crate::dockerlog::looks_like(&bytes) {
            return None;
        }
        // A buffer whose file is still arriving holds a prefix of the rows and a tail a suffix;
        // either way the file is more document than the buffer is.
        let newlines = memchr::memchr_iter(b'\n', &bytes).count();
        if newlines + usize::from(!bytes.ends_with(b"\n")) != self.row_count() {
            return None;
        }
        // `text` ends a non-empty document with exactly one newline, and dropped the `\r` of
        // every ending it found: one newline is the document, none needs it back, and two - or a
        // bare `\r` at the end - mean these bytes are not it.
        let last = bytes.last().copied();
        let before = bytes.len().checked_sub(2).map(|i| bytes[i]);
        match (last, before) {
            (None, _) => Some(bytes),
            (Some(b'\n'), Some(p)) if p != b'\n' => Some(bytes),
            (Some(b'\n'), _) | (Some(b'\r'), _) => None,
            (Some(_), _) => {
                bytes.push(b'\n');
                Some(bytes)
            }
        }
    }

    fn remove_empty_line(&mut self, row: usize) -> bool {
        if row < self.lines.len() && self.lines[row].is_empty() && self.lines.len() > 1 {
            self.lines.remove(row);
            true
        } else {
            false
        }
    }

    pub fn insert_char(&mut self, row: usize, col: usize, ch: char) {
        if let Some(line) = self.lines.get_mut(row) {
            line.insert(col.min(line.len()), ch);
        }
    }

    pub fn delete_at(&mut self, row: usize, col: usize) -> bool {
        let n = self.lines.len();
        if row >= n {
            return false;
        }
        let l = self.line_len(row);
        if col < l {
            self.lines[row].remove(col);
            self.remove_empty_line(row);
            true
        } else if row + 1 < n {
            let mut next = self.lines.remove(row + 1);
            self.lines[row].append(&mut next);
            true
        } else {
            false
        }
    }

    pub fn backspace(&mut self, row: usize, col: usize) {
        if col > 0 {
            self.lines[row].remove(col - 1);
            self.remove_empty_line(row);
        } else if row > 0 {
            let line = self.lines.remove(row);
            self.lines[row - 1].extend(line);
        }
    }

    pub fn newline(&mut self, row: usize, col: usize) {
        let col = col.min(self.line_len(row));
        let right: Vec<char> = self.lines[row].drain(col..).collect();
        self.lines.insert(row + 1, right);
    }

    /// Cut the region [a, b) in row-major order.
    pub fn cut_range(&mut self, a: Pos, b: Pos) -> Vec<Vec<char>> {
        let mut out: Vec<Vec<char>> = Vec::new();
        if a.row == b.row {
            let frag: Vec<char> = self.lines[a.row].drain(a.col..b.col).collect();
            out.push(frag);
            self.remove_empty_line(a.row);
            return out;
        }
        let first: Vec<char> = self.lines[a.row].drain(a.col..).collect();
        if !first.is_empty() {
            out.push(first);
        }
        let first_removed = self.remove_empty_line(a.row) as usize;
        // Whole rows strictly between a's and b's rows; `end` is exclusive and in
        // POST-removal coordinates.
        let r = a.row + 1 - first_removed;
        let end = b.row - first_removed;
        if r < end {
            out.extend(self.lines.drain(r, end));
        }
        // b's row now sits right after what remains above it.
        let b_row = a.row + 1 - first_removed;
        let len = self.lines[b_row].len();
        let last_end = b.col.min(len);
        let last: Vec<char> = self.lines[b_row].drain(..last_end).collect();
        if !last.is_empty() {
            out.push(last);
        }
        self.remove_empty_line(b_row);
        out
    }

    /// Copy the region [a, b) in row-major order, without modifying the buffer.
    pub fn copy_range(&self, a: Pos, b: Pos) -> Vec<Vec<char>> {
        let mut out: Vec<Vec<char>> = Vec::new();
        if a.row == b.row {
            out.push(self.lines[a.row][a.col..b.col].to_vec());
            return out;
        }
        let first = self.lines[a.row][a.col..].to_vec();
        if !first.is_empty() {
            out.push(first);
        }
        for r in a.row + 1..b.row {
            out.push(self.lines[r].clone());
        }
        let last = self.lines[b.row][..b.col].to_vec();
        if !last.is_empty() {
            out.push(last);
        }
        if out.is_empty() {
            out.push(Vec::new());
        }
        out
    }

    /// Insert lines as new rows starting at `row`, pushing existing rows down.
    pub fn insert_lines_at(&mut self, row: usize, lines: Vec<Vec<char>>) -> usize {
        let row = row.min(self.lines.len());
        let n = lines.len();
        for (i, l) in lines.into_iter().enumerate() {
            self.lines.insert(row + i, l);
        }
        if self.lines.is_empty() {
            self.lines.push(Vec::new());
        }
        n
    }

    /// Merge a text fragment into (row, col) on the same line.
    pub fn merge_inline(&mut self, row: usize, col: usize, frag: &[char]) {
        if let Some(line) = self.lines.get_mut(row) {
            let c = col.min(line.len());
            for (i, ch) in frag.iter().enumerate() {
                line.insert(c + i, *ch);
            }
        }
    }

    pub fn find_all(&self, needle: &str) -> Vec<Pos> {
        let mut out = Vec::new();
        let n: Vec<char> = needle.chars().collect();
        if n.is_empty() {
            return out;
        }
        for (row, line) in self.lines.iter().enumerate() {
            let mut i = 0;
            while i + n.len() <= line.len() {
                if line[i..i + n.len()] == n[..] {
                    out.push(Pos { row, col: i });
                }
                i += 1;
            }
        }
        out
    }

    /// First occurrence strictly after `from`, wrapping to the start.
    pub fn find_next(&self, from: Pos, needle: &str) -> Option<Pos> {
        let all = self.find_all(needle);
        all.iter()
            .copied()
            .find(|m| *m > from)
            .or_else(|| all.first().copied())
    }

    pub fn replace_at(&mut self, pos: Pos, find: &str, with: &str) -> bool {
        let n: Vec<char> = find.chars().collect();
        let w: Vec<char> = with.chars().collect();
        let Some(line) = self.lines.get_mut(pos.row) else {
            return false;
        };
        if pos.col + n.len() > line.len() || line[pos.col..pos.col + n.len()] != n[..] {
            return false;
        }
        line.splice(pos.col..pos.col + n.len(), w.iter().cloned());
        self.modified = true;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buf(text: &str) -> Buffer {
        let lines: Vec<Vec<char>> = text.lines().map(|l| l.chars().collect()).collect();
        let lines = if lines.is_empty() {
            vec![Vec::new()]
        } else {
            lines
        };
        Buffer {
            lines: Rows::from_vec(lines),
            name: None,
            modified: false,
            crlf: false,
            encoding: Encoding::Utf8,
            binary: false,
            disk: None,
        }
    }

    fn lines_of(b: &Buffer) -> Vec<String> {
        b.lines.iter().map(|l| l.iter().collect()).collect()
    }

    // ---------- text / clamp ----------

    #[test]
    fn text_trailing_newline() {
        assert_eq!(buf("abc").text(), "abc\n");
        assert_eq!(buf("a\nb").text(), "a\nb\n");
        assert_eq!(buf("").text(), "");
        assert_eq!(buf("a\n").text(), "a\n");
    }

    #[test]
    fn clamp_inbounds() {
        let b = buf("ab\ncdef");
        assert_eq!(b.clamp(Pos { row: 9, col: 9 }), Pos { row: 1, col: 4 });
        assert_eq!(b.clamp(Pos { row: 1, col: 2 }), Pos { row: 1, col: 2 });
    }

    // ---------- edits ----------

    #[test]
    fn newline_split() {
        let mut b = buf("abcd");
        b.newline(0, 2);
        assert_eq!(lines_of(&b), vec!["ab", "cd"]);
    }

    #[test]
    fn backspace_joins_lines() {
        let mut b = buf("ab\ncd");
        b.backspace(1, 0);
        assert_eq!(lines_of(&b), vec!["abcd"]);
    }

    #[test]
    fn delete_at_joins_lines() {
        let mut b = buf("ab\ncd");
        assert!(b.delete_at(0, 2));
        assert_eq!(lines_of(&b), vec!["abcd"]);
        assert!(!b.delete_at(0, 4));
    }

    // ---------- cut_range ----------

    #[test]
    fn cut_range_single_row() {
        let mut b = buf("hello world");
        let out = b.cut_range(Pos { row: 0, col: 0 }, Pos { row: 0, col: 5 });
        assert_eq!(out, vec!["hello".chars().collect::<Vec<char>>()]);
        assert_eq!(lines_of(&b), vec![" world"]);
    }

    #[test]
    fn cut_range_multi_row_keeps_endpoints() {
        let mut b = buf("aaa\nbbb\nccc\nddd");
        let out = b.cut_range(Pos { row: 0, col: 1 }, Pos { row: 3, col: 2 });
        assert_eq!(
            out.iter()
                .map(|l| l.iter().collect::<String>())
                .collect::<Vec<_>>(),
            vec!["aa", "bbb", "ccc", "dd"]
        );
        assert_eq!(lines_of(&b), vec!["a", "d"]);
    }

    #[test]
    fn cut_range_whole_lines_no_infinite_loop() {
        let mut b = buf("111\n222\n333\n444");
        let out = b.cut_range(Pos { row: 0, col: 0 }, Pos { row: 2, col: 0 });
        assert_eq!(
            out.iter()
                .map(|l| l.iter().collect::<String>())
                .collect::<Vec<_>>(),
            vec!["111", "222"]
        );
        assert_eq!(lines_of(&b), vec!["333", "444"]);
    }

    #[test]
    fn cut_range_first_row_removed() {
        let mut b = buf("x\naaa\nbbb\nccc");
        // (0,0) cuts all of 'x': the first row is removed, shifting indices.
        let out = b.cut_range(Pos { row: 0, col: 0 }, Pos { row: 3, col: 1 });
        assert_eq!(
            out.iter()
                .map(|l| l.iter().collect::<String>())
                .collect::<Vec<_>>(),
            vec!["x", "aaa", "bbb", "c"]
        );
        assert_eq!(lines_of(&b), vec!["cc"]);
    }

    #[test]
    fn cut_range_empty_buffer_safe() {
        let mut b = buf("");
        let out = b.cut_range(Pos { row: 0, col: 0 }, Pos { row: 0, col: 0 });
        assert!(out.is_empty() || out.iter().all(|l| l.is_empty()));
        assert_eq!(b.row_count(), 1);
    }

    // ---------- copy_range ----------

    #[test]
    fn copy_range_single_row() {
        let b = buf("hello world");
        let out = b.copy_range(Pos { row: 0, col: 0 }, Pos { row: 0, col: 5 });
        assert_eq!(out, vec!["hello".chars().collect::<Vec<char>>()]);
        assert_eq!(lines_of(&b), vec!["hello world"]);
    }

    #[test]
    fn copy_range_multi_row_keeps_endpoints() {
        let b = buf("aaa\nbbb\nccc\nddd");
        let out = b.copy_range(Pos { row: 0, col: 1 }, Pos { row: 3, col: 2 });
        assert_eq!(
            out.iter()
                .map(|l| l.iter().collect::<String>())
                .collect::<Vec<_>>(),
            vec!["aa", "bbb", "ccc", "dd"]
        );
        assert_eq!(lines_of(&b), vec!["aaa", "bbb", "ccc", "ddd"]);
    }

    #[test]
    fn copy_range_whole_lines() {
        let b = buf("111\n222\n333\n444");
        let out = b.copy_range(Pos { row: 0, col: 0 }, Pos { row: 2, col: 0 });
        assert_eq!(
            out.iter()
                .map(|l| l.iter().collect::<String>())
                .collect::<Vec<_>>(),
            vec!["111", "222"]
        );
        assert_eq!(lines_of(&b), vec!["111", "222", "333", "444"]);
    }

    #[test]
    fn copy_range_empty_region() {
        // Same-row a == b: the single-row branch always pushes, even empty.
        let b = buf("hello world");
        let out = b.copy_range(Pos { row: 0, col: 3 }, Pos { row: 0, col: 3 });
        assert_eq!(out, vec![Vec::<char>::new()]);
        let b2 = buf("abc\nd");
        let out2 = b2.copy_range(Pos { row: 0, col: 3 }, Pos { row: 1, col: 0 });
        assert_eq!(out2, vec![Vec::<char>::new()]);
    }

    // ---------- insert / merge ----------

    #[test]
    fn insert_lines_at_middle() {
        let mut b = buf("a\nc");
        let new: Vec<Vec<char>> = vec!["b".chars().collect()];
        b.insert_lines_at(1, new);
        assert_eq!(lines_of(&b), vec!["a", "b", "c"]);
    }

    #[test]
    fn merge_inline_mid() {
        let mut b = buf("helo");
        b.merge_inline(0, 2, &"l".chars().collect::<Vec<char>>());
        assert_eq!(lines_of(&b), vec!["hello"]);
    }

    // ---------- insert_char ----------

    #[test]
    fn insert_char_mid() {
        let mut b = buf("helo");
        b.insert_char(0, 2, 'l');
        assert_eq!(lines_of(&b), vec!["hello"]);
    }

    #[test]
    fn insert_char_eol_clamps() {
        // col past EOL is clamped to the line length
        let mut b = buf("ab");
        b.insert_char(0, 99, '!');
        assert_eq!(lines_of(&b), vec!["ab!"]);
    }

    #[test]
    fn insert_char_empty_buffer() {
        let mut b = buf("");
        b.insert_char(0, 0, 'x');
        assert_eq!(lines_of(&b), vec!["x"]);
    }

    #[test]
    fn insert_char_bad_row_no_op() {
        // silent no-op on a row that does not exist
        let mut b = buf("ab");
        b.insert_char(5, 0, 'x');
        assert_eq!(lines_of(&b), vec!["ab"]);
    }

    // ---------- find / replace ----------

    #[test]
    fn find_all_multiple() {
        let b = buf("a a\naa");
        let m = b.find_all("a");
        assert_eq!(
            m,
            vec![
                Pos { row: 0, col: 0 },
                Pos { row: 0, col: 2 },
                Pos { row: 1, col: 0 },
                Pos { row: 1, col: 1 }
            ]
        );
    }

    #[test]
    fn find_next_wraps() {
        let b = buf("x\nx");
        let from = Pos { row: 1, col: 1 };
        // strictly after (1,1) wraps to the first match
        assert_eq!(b.find_next(from, "x"), Some(Pos { row: 0, col: 0 }));
    }

    #[test]
    fn replace_at_basic() {
        let mut b = buf("foo bar");
        b.replace_at(Pos { row: 0, col: 0 }, "foo", "baz");
        assert_eq!(lines_of(&b), vec!["baz bar"]);
        assert!(b.modified);
    }

    #[test]
    fn find_all_overlap() {
        // overlapping matches are kept: scan steps by 1, not by needle length
        let b = buf("aaa");
        assert_eq!(
            b.find_all("aa"),
            vec![Pos { row: 0, col: 0 }, Pos { row: 0, col: 1 }]
        );
        let b2 = buf("aaaa");
        assert_eq!(
            b2.find_all("aa"),
            vec![
                Pos { row: 0, col: 0 },
                Pos { row: 0, col: 1 },
                Pos { row: 0, col: 2 }
            ]
        );
    }

    #[test]
    fn replace_at_longer() {
        let mut b = buf("foo bar");
        assert!(b.replace_at(Pos { row: 0, col: 0 }, "foo", "foobar"));
        assert_eq!(lines_of(&b), vec!["foobar bar"]);
    }

    #[test]
    fn replace_at_shorter() {
        let mut b = buf("foo bar");
        assert!(b.replace_at(Pos { row: 0, col: 0 }, "foo", "f"));
        assert_eq!(lines_of(&b), vec!["f bar"]);
    }

    #[test]
    fn replace_at_multibyte() {
        // positions and lengths are in chars, not bytes
        let mut b = buf("héllo");
        assert!(b.replace_at(Pos { row: 0, col: 1 }, "é", "e"));
        assert_eq!(lines_of(&b), vec!["hello"]);
    }

    #[test]
    fn replace_at_non_match_returns_false() {
        let mut b = buf("foo bar");
        assert!(!b.replace_at(Pos { row: 0, col: 1 }, "foo", "x"));
        assert_eq!(lines_of(&b), vec!["foo bar"]);
        assert!(!b.modified);
    }

    #[test]
    fn replace_at_past_eol_false() {
        // match would run past end of line
        let mut b = buf("foo bar");
        assert!(!b.replace_at(Pos { row: 0, col: 5 }, "foo", "x"));
        assert_eq!(lines_of(&b), vec!["foo bar"]);
        assert!(!b.modified);
    }

    #[test]
    fn replace_at_bad_row_false() {
        let mut b = buf("foo bar");
        assert!(!b.replace_at(Pos { row: 3, col: 0 }, "foo", "x"));
        assert!(!b.modified);
    }

    // ---------- crlf ----------

    fn tmp_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rano_{}_{}", tag, std::process::id()))
    }

    #[test]
    fn crlf_roundtrip() {
        let path = tmp_path("crlf_rt");
        fs::write(&path, "a\r\nb\r\n").unwrap();
        let b = Buffer::from_file(&path).unwrap();
        let _ = fs::remove_file(&path);
        assert!(b.crlf);
        // in-buffer text is normalized to \n
        assert_eq!(b.text(), "a\nb\n");
        // file_text() restores the original line endings
        assert_eq!(b.file_text(), "a\r\nb\r\n");
    }

    #[test]
    fn crlf_lf_file_untouched() {
        let path = tmp_path("crlf_lf");
        fs::write(&path, "a\nb\n").unwrap();
        let b = Buffer::from_file(&path).unwrap();
        let _ = fs::remove_file(&path);
        assert!(!b.crlf);
        assert_eq!(b.text(), "a\nb\n");
        assert_eq!(b.file_text(), b.text());
    }

    #[test]
    fn crlf_mixed_eol_detected() {
        // Any \r\n in the file flips the flag, so LF-only rows come back with \r\n on save.
        let path = tmp_path("crlf_mixed");
        fs::write(&path, "a\nb\r\n").unwrap();
        let b = Buffer::from_file(&path).unwrap();
        let _ = fs::remove_file(&path);
        assert!(b.crlf);
        assert_eq!(b.text(), "a\nb\n");
        assert_eq!(b.file_text(), "a\r\nb\r\n");
    }

    #[test]
    fn crlf_file_text_trailing_rule() {
        // file_text() mirrors text()'s trailing-newline rule exactly: it is text() with every
        // \n swapped for \r\n.
        for c in ["a\n", "a\n\n", "", "a\nb\n\n"] {
            let mut b = buf(c);
            b.crlf = true;
            assert_eq!(b.file_text(), b.text().replace('\n', "\r\n"));
        }
        // empty last row: no EXTRA trailing newline (join separator remains)
        let mut b = buf("a\n\n");
        b.crlf = true;
        assert_eq!(b.file_text(), "a\r\n");
    }

    // ---------- pristine_bytes ----------

    /// Write `body`, read it back, and keep the path for the test to clean up.
    fn opened(tag: &str, body: &[u8]) -> (PathBuf, Buffer) {
        let path = tmp_path(&format!("pristine_{tag}"));
        fs::write(&path, body).expect("write the fixture");
        let b = Buffer::from_file(&path).expect("read the fixture");
        (path, b)
    }

    /// The rule the fast path rests on: whatever it hands back IS `text()`.
    #[test]
    fn pristine_bytes_are_the_text_of_a_file_nobody_touched() {
        let cases: [(&str, &[u8]); 6] = [
            ("empty", b""),
            ("one_row", b"a\n"),
            ("no_final_newline", b"a\nb"),
            ("cr_inside_a_row", b"a\rb\n"),
            ("multibyte", "caf\u{e9} \u{1f600}\nb\u{e9}\n".as_bytes()),
            ("nul_in_a_text_file", b"a\0b\n"),
        ];
        for (tag, body) in cases {
            let (path, b) = opened(tag, body);
            assert_eq!(
                b.pristine_bytes(),
                Some(b.text().into_bytes()),
                "{tag}: the bytes must be the document"
            );
            let _ = fs::remove_file(&path);
        }
    }

    /// The endings `text` does not reproduce: it puts exactly one newline at the end of a
    /// non-empty document, and it dropped the `\r` of every line ending it saw.
    #[test]
    fn pristine_bytes_refuse_an_ending_that_is_not_the_documents() {
        let cases: [(&str, &[u8]); 4] = [
            ("one_newline_only", b"\n"),
            ("two_final_newlines", b"a\n\n"),
            ("three_final_newlines", b"a\n\n\n"),
            ("bare_cr_at_the_end", b"a\r"),
        ];
        for (tag, body) in cases {
            let (path, b) = opened(tag, body);
            assert_eq!(
                b.pristine_bytes(),
                None,
                "{tag}: the file is not the document"
            );
            let _ = fs::remove_file(&path);
        }
    }

    /// A docker log is unwrapped by the loader thread, which sets `docker` from `looks_like` and
    /// puts the container's text in the rows, while `adopt_read` points `name` and `disk` at the
    /// raw file. One record per line keeps the newline count equal, so only this test tells them
    /// apart.
    #[test]
    fn pristine_bytes_refuse_a_file_the_reader_unwrapped() {
        let raw = b"{\"log\":\"hello\\n\",\"stream\":\"stdout\"}\n\
                    {\"log\":\"world\\n\",\"stream\":\"stdout\"}\n";
        let path = tmp_path("pristine_docker_log");
        fs::write(&path, raw).expect("write the fixture");
        assert!(
            crate::dockerlog::looks_like(raw),
            "the loader would unwrap this file"
        );
        // The rows the loader thread hands back, adopted the way `adopt_read` adopts them.
        let mut b = Buffer::from_text("hello\nworld\n", Some(path.clone()), Encoding::Utf8);
        b.disk = DiskStamp::of(&path);
        assert_ne!(
            b.text().into_bytes(),
            raw.to_vec(),
            "the rows must be the unwrapped document, or the case proves nothing"
        );
        assert_eq!(b.pristine_bytes(), None, "the file is not the document");
        let _ = fs::remove_file(&path);
    }

    /// Every encoding but plain UTF-8 maps its bytes to characters differently than `text`
    /// writes them - including the BOM, which was stripped on the way in.
    #[test]
    fn pristine_bytes_refuse_an_encoding_that_is_not_plain_utf8() {
        let mut utf16 = vec![0xFFu8, 0xFE];
        for u in "a\n".encode_utf16() {
            utf16.extend_from_slice(&u.to_le_bytes());
        }
        let mut past_sniff = vec![b'a'; 100 * 1024];
        past_sniff.push(b'\n');
        past_sniff.push(0xff);
        let cases: [(&str, Vec<u8>); 4] = [
            ("utf8_bom", "\u{feff}a\n".as_bytes().to_vec()),
            ("utf16le", utf16),
            ("cp1252", vec![b'a', 0xff, 0xfe, b'\n']),
            // Valid across the 64 KiB a sniff reads and broken past it: the rows are what the
            // whole file decoded to, not these bytes.
            ("invalid_past_the_sniff", past_sniff),
        ];
        for (tag, body) in cases {
            let (path, b) = opened(tag, &body);
            assert_eq!(b.pristine_bytes(), None, "{tag}: bytes, not characters");
            let _ = fs::remove_file(&path);
        }
    }

    /// An edit makes the rows the truth; the file is the document as it was, not as it is.
    /// `edit_invalidate` is what raises the flag for every keystroke the editor takes.
    #[test]
    fn pristine_bytes_refuse_an_edited_buffer() {
        let (path, mut b) = opened("edited", b"one\ntwo\n");
        assert!(b.pristine_bytes().is_some(), "before the edit");
        b.insert_char(0, 3, '!');
        b.modified = true;
        assert_eq!(b.pristine_bytes(), None, "an edited buffer is not its file");
        let _ = fs::remove_file(&path);
    }

    /// A file someone else wrote since the buffer read it: once where only the mtime says so,
    /// once where the length does.
    #[test]
    fn pristine_bytes_refuse_a_file_changed_under_the_buffer() {
        let (path, b) = opened("changed_len", b"one\ntwo\n");
        fs::write(&path, "one\ntwo\nthree\n").expect("rewrite the fixture");
        assert_eq!(b.pristine_bytes(), None, "the file grew under the buffer");
        let _ = fs::remove_file(&path);

        let (path, b) = opened("changed_mtime", b"one\ntwo\n");
        fs::write(&path, "ONE\ntwo\n").expect("rewrite the fixture");
        assert_eq!(b.pristine_bytes(), None, "same length, other bytes");
        let _ = fs::remove_file(&path);
    }

    /// A buffer with no name, one with a name and no stamp, and one whose file is gone.
    #[test]
    fn pristine_bytes_refuse_a_buffer_that_is_not_a_file() {
        let mut b = Buffer::from_text("one\ntwo\n", None, Encoding::Utf8);
        assert_eq!(b.pristine_bytes(), None, "no name at all");
        let path = tmp_path("pristine_never");
        let _ = fs::remove_file(&path);
        b.name = Some(path.clone());
        assert_eq!(b.pristine_bytes(), None, "a name, no file, no stamp");
        fs::write(&path, "one\ntwo\n").expect("write the fixture");
        assert_eq!(b.pristine_bytes(), None, "a file the buffer never read");
        let _ = fs::remove_file(&path);

        let (path, b) = opened("gone", b"one\ntwo\n");
        fs::remove_file(&path).expect("remove the fixture");
        assert_eq!(b.pristine_bytes(), None, "the file is gone");
    }

    /// The loader delivers rows in batches and a tail starts partway through: either way the
    /// file is more document than the buffer is, and the row count is what says so.
    #[test]
    fn pristine_bytes_refuse_a_prefix_or_a_tail() {
        let (path, whole) = opened("rows", b"one\ntwo\nthree\n");
        assert!(
            whole.pristine_bytes().is_some(),
            "the fixture itself is whole"
        );
        let cases: [(&str, Vec<Vec<char>>); 3] = [
            (
                "prefix",
                vec!["one".chars().collect(), "two".chars().collect()],
            ),
            (
                "tail",
                vec!["two".chars().collect(), "three".chars().collect()],
            ),
            ("none_yet", vec![Vec::new()]),
        ];
        for (tag, rows) in cases {
            let mut b = Buffer::new();
            b.name = Some(path.clone());
            b.disk = DiskStamp::of(&path);
            b.set_rows(rows);
            assert_eq!(b.pristine_bytes(), None, "{tag}: not the whole file");
        }
        let _ = fs::remove_file(&path);
    }

    /// A save writes `file_bytes`, which for plain UTF-8 is exactly `text()`: the buffer is its
    /// file again, stamp and all.
    #[test]
    fn pristine_bytes_come_back_with_a_save() {
        let (path, mut b) = opened("saved", b"one\ntwo\n");
        b.insert_char(0, 3, '!');
        b.modified = true;
        assert_eq!(b.pristine_bytes(), None, "unsaved");
        fs::write(&path, b.file_bytes().expect("encode the buffer")).expect("write it out");
        b.modified = false;
        b.disk = DiskStamp::of(&path);
        assert_eq!(
            b.pristine_bytes(),
            Some(b.text().into_bytes()),
            "saved, so the file is the document again"
        );
        let _ = fs::remove_file(&path);
    }
}
