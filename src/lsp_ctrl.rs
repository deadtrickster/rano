//! LSP session control: start the server for the current buffer, adopt async
//! handshakes, debounce didChange, and surface diagnostics.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::buffer::Pos;
use crate::editor::Editor;
use crate::editor::widen_zero_width;
use crate::lsp;
use crate::syntax;

impl Editor {
    /// Send the pending didChange once the 300 ms debounce has elapsed; the flag clears even
    /// with no client, so a later handshake never sends a stale change.
    pub(crate) fn lsp_flush(&mut self, now: Instant) -> bool {
        let bs = self.bs_mut();
        if !bs.lsp_dirty || now < bs.lsp_last_send + Duration::from_millis(300) {
            return false;
        }
        // No client and none on its way: there is nothing to send the change to, and a
        // handshake says what the document is when it opens it.
        if bs.lsp.is_none() && bs.lsp_starting.is_none() {
            bs.lsp_dirty = false;
            bs.lsp_last_send = now;
            return false;
        }
        self.lsp_push(now)
    }

    /// Push what the buffer owes its server: one range when the span says which rows
    /// changed and the server takes ranges, else the whole document.
    ///
    /// A send that did not go out leaves the flag and the span standing. Clearing them
    /// would leave the server holding a document that no later change ever corrects.
    pub(crate) fn lsp_push(&mut self, now: Instant) -> bool {
        let bs = self.bs_mut();
        if !bs.lsp_dirty {
            return false;
        }
        let Some(l) = bs.lsp.as_mut() else {
            return false;
        };
        // A client that cannot write gets no text built for it. `Buffer::text` is the
        // document-sized cost this path exists to remove, and a server that has stopped
        // but is not yet dropped would make it every tick. The flag and the span stay
        // standing, so a live client still gets everything it missed.
        if !l.can_send() {
            bs.lsp_last_send = now;
            return false;
        }
        let rows = bs.buf.row_count();
        // A document ends with a newline unless its last row is the empty one that leaves:
        // its end is a line start, which is what every position in a didChange is.
        let last_empty = bs
            .buf
            .row_opt(rows.saturating_sub(1))
            .is_none_or(|r| r.is_empty());
        let end = ((rows - usize::from(last_empty)) as u64, 0);
        let sent = match bs.lsp_span {
            Some(span) if l.wants_ranges() => {
                let (lo, hi) = span.mid(rows, last_empty);
                let text = span_text(&bs.buf, lo, hi);
                match l.change_span(span, rows, last_empty, end, &text) {
                    lsp::Change::NoRoom => l.change(&bs.buf.text()).went(),
                    other => other.went(),
                }
            }
            _ => l.change(&bs.buf.text()).went(),
        };
        if sent {
            bs.lsp_dirty = false;
            bs.lsp_last_send = now;
            bs.lsp_span = Some(lsp::DocSpan::synced(rows));
        }
        sent
    }

    // ---------- LSP ----------

    /// Start (or restart) the server to match the buffer's file name and language.
    pub(crate) fn lsp_sync(&mut self) {
        let bs = self.bs_mut();
        // A view starts no server: it would report on a document that is not the file.
        if bs.synthetic {
            if bs.lsp.take().is_some() {
                bs.lsp_diags.clear();
            }
            return;
        }
        let Some(name) = bs.buf.name.clone() else {
            if bs.lsp.take().is_some() {
                bs.lsp_diags.clear();
            }
            return;
        };
        let first_line = bs.buf.row_opt(0).map(|l| l.iter().collect::<String>());
        let Some(lang) = syntax::detect(Some(&name), first_line.as_deref()) else {
            if bs.lsp.take().is_some() {
                bs.lsp_diags.clear();
            }
            return;
        };
        let need = match &bs.lsp {
            Some(c) => c.lang != lang || c.doc_path.as_ref() != Some(&name),
            None => true,
        };
        if !need {
            return;
        }
        if let Some(mut old) = bs.lsp.take() {
            // The lookup in flight, if any, was asked of this server. With it gone the
            // answer never comes, and a record left here is a jump waiting to happen.
            bs.def_ask = None;
            old.shutdown();
        }
        bs.lsp_diags.clear();
        // A language with no server is highlighting-only: the old client is shut
        // down above, nothing spawns, and no error is flashed.
        if lsp::command_for(lang).is_none() {
            return;
        }
        // From the absolute path: a relative name's parent is the empty path,
        // and a root of "" is no project.
        let dir = std::path::absolute(&name)
            .unwrap_or_else(|_| name.clone())
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        let root = match lang {
            syntax::Lang::Rust => lsp::find_project_root(&dir, "Cargo.toml"),
            syntax::Lang::Go => lsp::find_project_root(&dir, "go.mod"),
            syntax::Lang::Python => lsp::find_project_root(&dir, "pyproject.toml"),
            syntax::Lang::C => lsp::find_project_root(&dir, "compile_commands.json"),
            // JS/TS projects are rooted by package.json, PHP by composer.json, Ruby
            // by the Gemfile.
            syntax::Lang::JavaScript | syntax::Lang::TypeScript | syntax::Lang::Tsx => {
                lsp::find_project_root(&dir, "package.json")
            }
            syntax::Lang::Php => lsp::find_project_root(&dir, "composer.json"),
            syntax::Lang::Ruby => lsp::find_project_root(&dir, "Gemfile"),
            // CL projects are rooted by .asd files whose names vary, so there is no
            // marker to walk up for.
            syntax::Lang::Bash | syntax::Lang::Json | syntax::Lang::CommonLisp => dir,
            // The rest have no reliable single marker: the file's own directory.
            _ => dir,
        };
        let text = bs.buf.text();
        // What the didOpen carries is the document as it is, so nothing is owed: edits made
        // from here widen the span, and the handshake's didOpen text is their baseline.
        bs.lsp_span = Some(lsp::DocSpan::synced(bs.buf.row_count()));
        bs.lsp_dirty = false;
        // Async handshake: `lsp_poll` adopts the client when the background
        // initialize finishes; dropping a stale receiver shuts it down.
        bs.lsp_starting = Some((
            name.display().to_string(),
            lsp::LspClient::spawn_async(lang, &root, &name, &text),
        ));
    }

    /// Adopt a finished async handshake, then drain notifications into `lsp_diags`:
    /// the latest report is the latest one. True when diagnostics were replaced.
    pub(crate) fn lsp_poll(&mut self) -> bool {
        let mut dirty = false;
        let pending = self.bs_mut().lsp_starting.take();
        if let Some((tag, rx)) = pending {
            let started_for = self
                .bs()
                .buf
                .name
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            match rx.try_recv() {
                Ok(Ok(client)) => {
                    if tag == started_for {
                        let bs = self.bs_mut();
                        // Edits made during the handshake only widened the span, and a
                        // flush in that window kept it: with no edit there is nothing to
                        // send, because the didOpen carried the document.
                        let rows = bs.buf.row_count();
                        bs.lsp_dirty = bs.lsp_span.is_none_or(|s| !s.is_synced(rows));
                        bs.lsp = Some(client);
                    }
                    // Stale: dropping `client` here runs shutdown.
                }
                Ok(Err(e)) => {
                    if tag == started_for {
                        self.flash(&e);
                    }
                    // Stale failures are silent.
                }
                // Still waiting: keep the handshake in flight.
                Err(mpsc::TryRecvError::Empty) => self.bs_mut().lsp_starting = Some((tag, rx)),
                // Handshake thread died without a result: give up silently.
                Err(mpsc::TryRecvError::Disconnected) => {}
            }
        }
        let events = match self.bs_mut().lsp.as_mut() {
            Some(l) => l.poll(),
            None => Vec::new(),
        };
        for e in events {
            match e {
                lsp::LspEvent::Diagnostics { mut diags, .. } => {
                    let bs = self.bs_mut();
                    widen_zero_width(&mut diags, &bs.buf.rows_vec());
                    bs.lsp_diags = diags;
                    dirty = true;
                }
                lsp::LspEvent::Completion { id, items } => {
                    self.complete_response(id, items);
                    dirty = true;
                }
                // `window/showMessage`: the server speaking to the operator, so it is
                // flashed rather than logged.
                lsp::LspEvent::ShowMessage(text) => {
                    self.flash(&text);
                    dirty = true;
                }
                // The server stopped. Nothing will answer now, and its last words are the
                // only thing that says why; a lookup in flight can never be answered.
                lsp::LspEvent::ServerGone(text) => {
                    self.bs_mut().def_ask = None;
                    self.flash(&text);
                    dirty = true;
                }
                // Server requests are answered inside client.poll().
                lsp::LspEvent::ServerRequest { .. } => {}
            }
        }
        dirty
    }

    /// A status-line summary of the latest diagnostics.
    pub(crate) fn lsp_status(&self) -> Option<String> {
        if self.bs().lsp_diags.is_empty() {
            return None;
        }
        let on_line: Vec<&lsp::Diagnostic> = self
            .bs()
            .lsp_diags
            .iter()
            .filter(|d| d.line == self.bs().cursor.row)
            .collect();
        if !on_line.is_empty() {
            let tag = match on_line[0].severity {
                1 => "E",
                2 => "W",
                3 => "I",
                _ => "H",
            };
            let mut s = format!("[{}] {}", tag, on_line[0].message);
            if on_line.len() > 1 {
                s.push_str(&format!(" (+{} more)", on_line.len() - 1));
            }
            return Some(s);
        }
        let errs = self
            .bs()
            .lsp_diags
            .iter()
            .filter(|d| d.severity == 1)
            .count();
        let warns = self
            .bs()
            .lsp_diags
            .iter()
            .filter(|d| d.severity == 2)
            .count();
        let mut parts = Vec::new();
        if errs > 0 {
            parts.push(format!(
                "{} error{}",
                errs,
                if errs == 1 { "" } else { "s" }
            ));
        }
        if warns > 0 {
            parts.push(format!(
                "{} warning{}",
                warns,
                if warns == 1 { "" } else { "s" }
            ));
        }
        if parts.is_empty() {
            return None;
        }
        Some(format!("LSP: {}", parts.join(", ")))
    }

    /// M-D: the next diagnostic below the cursor, wrapping to the first. Cols are
    /// UTF-16 units and can exceed the char count. Landing on a mark that carries a hunk
    /// draws it, so a suggestion is read before it is taken.
    pub(crate) fn jump_next_diag(&mut self) {
        let ds_all = self.all_diags();
        if ds_all.is_empty() {
            self.flash("No diagnostics");
            return;
        }
        let next = ds_all
            .iter()
            .find(|d| d.line > self.bs().cursor.row)
            .unwrap_or(&ds_all[0]);
        let target = Pos {
            row: next.line,
            col: next.col,
        };
        let bs = self.bs_mut();
        bs.cursor = target;
        bs.mark = None;
        // A hunk is shown, a plain diagnostic is not: chasing one mark closes the last
        // mark's view instead of walking the file under a stale picture.
        if !self.show_mark_hunk() && self.mark_view.is_some() {
            self.close_view();
        }
    }
}

/// The replacement text one ranged didChange carries: rows `[lo, hi)`, then the newline
/// the range's end leaves behind - every range but one ending at the start of a line, and
/// the last ending at the end of the document, which has a newline only if its last row
/// is not empty.
///
/// Rows `[lo, hi)` can be empty, and then the replacement is the empty text: that is a row
/// of the document dropped at its end, whose range has nothing after `lo` on this side and
/// rows to delete on the server's. A newline there is a blank line nothing ever removes.
pub(crate) fn span_text(buf: &crate::buffer::Buffer, lo: usize, hi: usize) -> String {
    let rows = buf.row_count();
    let mut text = String::new();
    for (i, row) in buf.rows_range(lo, hi).iter().enumerate() {
        if i > 0 {
            text.push('\n');
        }
        text.extend(row);
    }
    let last_nonempty = buf
        .row_opt(rows.saturating_sub(1))
        .is_some_and(|r| !r.is_empty());
    // A document that ends without a newline keeps it that way, and the newline that
    // separates the rows sent from the ones after them is part of the range either way.
    if hi < rows || (hi > lo && last_nonempty) {
        text.push('\n');
    }
    text
}
