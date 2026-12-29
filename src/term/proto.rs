//! Which picture protocol the terminal on the other end speaks, and what to do about the
//! multiplexer in front of it.
//!
//! Emitting the kitty protocol to a terminal that does not understand it is not a harmless
//! no-op: the bytes are typed at the operator's prompt. So the answer is decided once, here.

use std::time::Duration;

/// The kitty protocol's own capability question: a 1×1 RGB image, transferred but not
/// displayed, under [`QUERY_ID`]. A terminal that speaks it answers `OK`; one that does not
/// consumes the bytes silently.
pub const KITTY_QUERY: &[u8] = b"\x1b_Gi=107,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\";

/// The id [`KITTY_QUERY`] asks under, so a reply can be told from anything else on the wire.
pub const QUERY_ID: u32 = 107;

/// How long a capability query waits: a fifth of a second is enough, and longer is a stall at
/// startup.
pub const QUERY_TIMEOUT: Duration = Duration::from_millis(200);

/// How a picture can be put on the glass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Proto {
    /// Nothing: the caller draws its own fallback (a name, a size, a chord to open it).
    #[default]
    None,
    /// The kitty graphics protocol, written straight to the terminal.
    Kitty,
    /// The kitty graphics protocol, DCS-wrapped for tmux (`allow-passthrough` is on).
    KittyPassthrough,
    /// iTerm2's `OSC 1337;File=`: drawn at the cursor, into cells, with no id to place it by.
    Iterm,
}

/// The environment detection reads, as facts rather than a `std::env` call per question, so the
/// decision can be tested for every terminal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Env {
    /// `TERM`, verbatim.
    pub term: String,
    /// `TERM_PROGRAM`. Not forwarded over `ssh`, which is why `TERM` is asked first.
    pub term_program: String,
    /// `LC_TERMINAL` — iTerm2 sets it, and it survives a `TERM` that says `xterm-256color`.
    pub lc_terminal: String,
    /// `KITTY_WINDOW_ID` is set: the kitty family says so even behind a conservative `TERM`.
    pub kitty_window: bool,
    /// `TMUX` is set: there is a multiplexer between this program and the terminal.
    pub tmux: bool,
    /// What tmux said about `allow-passthrough`, when it was asked — `None` when nobody asked.
    pub passthrough: Option<bool>,
    /// `client_termname`: the terminal tmux is really talking to. `TERM_PROGRAM` does not cross
    /// ssh, so inside tmux this is the only name the client has.
    pub client_term: String,
    /// `client_termtype`: what that terminal answered to tmux's own XTVERSION, `ghostty 1.4.0`.
    pub client_type: String,
    /// tmux's `focus-events`, when it was asked: whether a pane is ever told it lost the focus.
    pub focus_events: Option<bool>,
    /// tmux said this pane is not the one in front.
    pub pane_hidden: bool,
}

impl Env {
    /// This process's environment: four variables and two flags, and no question to anything
    /// outside the process.
    pub fn now() -> Env {
        let var = |k: &str| std::env::var(k).unwrap_or_default();
        Env {
            term: var("TERM"),
            term_program: var("TERM_PROGRAM"),
            lc_terminal: var("LC_TERMINAL"),
            kitty_window: !var("KITTY_WINDOW_ID").is_empty(),
            tmux: !var("TMUX").is_empty(),
            passthrough: None,
            ..Env::default()
        }
    }

    /// Ask tmux, once, for the facts the decisions need: the client's real name, whether DCS
    /// sequences are forwarded, and where the focus is. Both commands are bounded — a hung tmux server must not
    /// stall the UI thread, and an unanswered one is simply no answer.
    pub fn ask_tmux(&mut self) {
        if !self.tmux {
            return;
        }
        if let Some(said) = tmux_said(&["display-message", "-p", TMUX_FACTS]) {
            self.tmux_facts(&said);
        }
        self.passthrough = match tmux_said(&["show-options", "-gv", "allow-passthrough"]).as_deref()
        {
            Some("on") | Some("all") => Some(true),
            Some(_) => Some(false),
            None => None,
        };
    }
}

/// The client's names and the focus, in one question. A name with a `|` in it is no name.
const TMUX_FACTS: &str =
    "#{client_termname}|#{client_termtype}|#{focus-events}|#{pane_active}|#{window_active}";

impl Env {
    /// The answer to [`TMUX_FACTS`], read.
    fn tmux_facts(&mut self, said: &str) {
        let mut f = said.split('|');
        let mut next = || f.next().unwrap_or_default().trim().to_string();
        self.client_term = next();
        self.client_type = next();
        self.focus_events = match next().as_str() {
            "1" | "on" => Some(true),
            "0" | "off" => Some(false),
            _ => None,
        };
        let (pane, window) = (next(), next());
        self.pane_hidden = pane == "0" || window == "0";
    }
}

/// A tmux command's answer, trimmed, or None if it did not answer within the query timeout.
fn tmux_said(args: &[&str]) -> Option<String> {
    let mut child = std::process::Command::new("tmux")
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + QUERY_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let out = child.wait_with_output().ok()?;
                return Some(String::from_utf8_lossy(&out.stdout).trim().to_string());
            }
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                return None;
            }
        }
    }
}

/// The terminal's family, by the names it goes by: a pure function of two strings so a test can
/// walk the whole list.
fn kitty_family(env: &Env) -> bool {
    let prog = env.term_program.to_ascii_lowercase();
    // Inside tmux the client's own name is the only one there is: `xterm-ghostty`, `xterm-kitty`,
    // `wezterm` are all the kitty family, whatever `TERM` and `TERM_PROGRAM` say.
    let client = env.client_term.to_ascii_lowercase();
    if client.contains("ghostty") || client.contains("kitty") || client.contains("wezterm") {
        return true;
    }
    env.kitty_window
        || env.term.contains("kitty")
        || env.term.contains("ghostty")
        || prog == "ghostty"
        || prog == "wezterm"
        || prog == "kitty"
        // WezTerm sets both; the lower-case check above already covers it, and this is the
        // spelling its own docs use.
        || prog == "rio"
}

/// A terminal that may send paste events: Ghostty or kitty by any of its names. The mode is asked
/// about before it is used, but some terminals print the question, so only these are asked.
pub(crate) fn paste_family(env: &Env) -> bool {
    let names = if env.tmux {
        [&env.client_term, &env.client_type]
    } else {
        [&env.term, &env.term_program]
    };
    (env.kitty_window && !env.tmux)
        || names.iter().any(|n| {
            let n = n.to_ascii_lowercase();
            n.contains("ghostty") || n.contains("kitty")
        })
}

/// iTerm2, by either name it leaves behind.
fn iterm_family(env: &Env) -> bool {
    let prog = env.term_program.to_ascii_lowercase();
    prog == "iterm.app" || env.lc_terminal.to_ascii_lowercase().contains("iterm")
}

/// A terminal that speaks mode 2033, the visibility reports: Ghostty and kitty. The same two
/// names as [`paste_family`], and stated twice rather than inherited from it: what the two share
/// is the kitty extensions, not one function's claim about the other.
pub(crate) fn visibility_family(env: &Env) -> bool {
    paste_family(env)
}

impl Proto {
    /// Does this terminal take a picture at all — the one question a renderer usually has.
    pub fn speaks(self) -> bool {
        self != Proto::None
    }

    /// The decision, from the environment and the operator's `images` override.
    ///
    /// `images` false is the override saying no, and it is answered first.
    pub fn of(env: &Env, images: bool) -> Proto {
        if !images {
            return Proto::None;
        }
        if env.tmux {
            // One protocol crosses tmux, and only with its permission: everything else is
            // swallowed, which is a picture missing with no error anywhere.
            return match (kitty_family(env), env.passthrough) {
                (true, Some(true)) => Proto::KittyPassthrough,
                _ => Proto::None,
            };
        }
        if kitty_family(env) {
            return Proto::Kitty;
        }
        if iterm_family(env) {
            return Proto::Iterm;
        }
        Proto::None
    }

    /// [`Proto::of`], and then the capability query where the names said nothing. Asked only
    /// when it can change the answer.
    pub fn detect(env: &Env, images: bool) -> Proto {
        let named = Proto::of(env, images);
        if named.speaks() || !images {
            return named;
        }
        if iterm_family(env) {
            // Named after all, just not by the first rung — nothing to ask.
            return named;
        }
        if env.tmux {
            // The client is unknown and tmux forwards: ask the terminal through the wrapper,
            // not bare — a bare query is swallowed by the multiplexer, never answered.
            if env.passthrough == Some(true) {
                let wrapped = Proto::KittyPassthrough.wrap(KITTY_QUERY);
                return after_answer(&wrapped, ask_bytes(&wrapped, QUERY_TIMEOUT).answered);
            }
            return Proto::None;
        }
        match ask_kitty(QUERY_TIMEOUT).answered {
            Some(true) => Proto::Kitty,
            _ => Proto::None,
        }
    }

    /// A whole stream of kitty sequences as this terminal must receive it: for tmux, EACH
    /// sequence in its own DCS wrapper, so a 4096-byte chunk is a wrapper of its own and no
    /// single wrapper grows past the multiplexer's input buffer.
    pub fn wrap_stream(self, bytes: &[u8]) -> Vec<u8> {
        match self {
            Proto::None => Vec::new(),
            Proto::Kitty | Proto::Iterm => bytes.to_vec(),
            Proto::KittyPassthrough => {
                let mut out = Vec::with_capacity(bytes.len() + 64);
                let mut rest = bytes;
                while !rest.is_empty() {
                    // Each `ESC _G ... ESC \` is a sequence of its own; anything that is not one
                    // goes out as it came.
                    let end = rest
                        .windows(2)
                        .position(|w| w == b"\x1b\\")
                        .map(|i| i + 2)
                        .unwrap_or(rest.len());
                    out.extend_from_slice(&self.wrap(&rest[..end]));
                    rest = &rest[end..];
                }
                out
            }
        }
    }

    /// A sequence as this terminal must receive it: unchanged for a direct kitty or iTerm2
    /// terminal, DCS-wrapped for tmux, dropped for [`Proto::None`] — a byte written to a terminal
    /// that cannot read it is text at the prompt.
    ///
    /// The wrapper doubles every `ESC`, which keeps the sequence's own from ending it early.
    pub fn wrap(self, seq: &[u8]) -> Vec<u8> {
        match self {
            Proto::None => Vec::new(),
            Proto::Kitty | Proto::Iterm => seq.to_vec(),
            Proto::KittyPassthrough => wrap_tmux(seq),
        }
    }
}

/// A sequence as a tmux client must receive it: inside a DCS wrapper whose own `ESC`s are
/// doubled, so tmux carries it to the terminal untouched — `allow-passthrough` on, and the pane
/// visible. Not a picture thing: a sequence tmux does not know itself is otherwise eaten, and
/// this is the only way past it. The wrapper's `<len>` field is left out, as
/// [`crate::term::clipboard`] leaves it out: tmux ignores it.
pub(crate) fn through_tmux(seq: &[u8]) -> Vec<u8> {
    Proto::KittyPassthrough.wrap(seq)
}

/// tmux's DCS passthrough wrapper: `ESC P tmux ; … ESC \`, with every `ESC` of the wrapped
/// sequence doubled so the sequence cannot end the wrapper early.
///
/// This is the whole of what a program can send through a multiplexer that forwards DCS, and it
/// is not only for pictures — a notification (see [`super::notify`]) is swallowed bare by tmux
/// just the same. One wrapper per sequence: a multiplexer's input buffer is smaller than a
/// terminal's, and a wrapper that overruns it loses the notification in the middle.
pub fn wrap_tmux(seq: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(seq.len() + 16);
    out.extend_from_slice(b"\x1bPtmux;");
    for b in seq {
        if *b == 0x1b {
            out.push(0x1b);
        }
        out.push(*b);
    }
    out.extend_from_slice(b"\x1b\\");
    out
}

/// What a capability query came back with: `answered` is the verdict, and `other` is every byte
/// read that was not the reply — the caller's input, which must reach its decoder.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Reply {
    pub answered: Option<bool>,
    pub other: Vec<u8>,
}

/// Ask the terminal whether it speaks the kitty graphics protocol, for at most `timeout`. The
/// question goes to stdout and the answer comes back on stdin, so this only works in raw mode
/// before a host starts reading — which is why it is the last rung.
pub fn ask_kitty(timeout: Duration) -> Reply {
    ask_bytes(KITTY_QUERY, timeout)
}

/// What a wrapped capability answer means: the client was unknown, tmux forwards, and the
/// terminal answered — so it is the kitty family behind the multiplexer.
fn after_answer(seq: &[u8], answered: Option<bool>) -> Proto {
    debug_assert!(seq.starts_with(b"\x1bPtmux;"), "asked through the wrapper");
    match answered {
        Some(true) => Proto::KittyPassthrough,
        _ => Proto::None,
    }
}

/// The capability question as these bytes must be written: bare for a direct terminal, wrapped
/// for tmux.
fn ask_bytes(seq: &[u8], timeout: Duration) -> Reply {
    let mut reply = Reply::default();
    if !write_out(seq) {
        return reply;
    }
    let deadline = std::time::Instant::now() + timeout;
    let mut seen: Vec<u8> = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break;
        }
        match read_in(left) {
            Some(chunk) if !chunk.is_empty() => {
                seen.extend_from_slice(&chunk);
                if let Some(answer) = kitty_answered(&seen) {
                    reply.answered = Some(answer);
                    break;
                }
            }
            // A closed stdin, or nothing within the timeout.
            _ => break,
        }
    }
    // Whatever is left after the reply (or everything, when there was none) belongs to the
    // caller's decoder.
    reply.other = match kitty_reply_span(&seen) {
        Some((_, end)) => seen[end..].to_vec(),
        None => seen,
    };
    reply
}

/// What the terminal said, out of the bytes read so far: `Some(true)` for `OK`, `Some(false)` for
/// a named refusal, `None` while the answer has not arrived.
pub fn kitty_answered(bytes: &[u8]) -> Option<bool> {
    let (what, _) = kitty_reply_span(bytes)?;
    Some(what)
}

/// The reply's own words and the byte just past it — `(true, end)` for `\x1b_Gi=107;OK\x1b\\`.
fn kitty_reply_span(bytes: &[u8]) -> Option<(bool, usize)> {
    let head = format!("\x1b_Gi={QUERY_ID};");
    let at = find(bytes, head.as_bytes())?;
    let body = at + head.len();
    let end = find(&bytes[body..], b"\x1b\\").map(|e| body + e)?;
    let said = &bytes[body..end];
    let ok = said.starts_with(b"OK");
    Some((ok, end + 2))
}

/// `needle` in `hay`, at or after the start.
fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).find(|i| &hay[*i..*i + needle.len()] == needle)
}

fn write_out(bytes: &[u8]) -> bool {
    use std::io::Write;
    let mut out = std::io::stdout();
    out.write_all(bytes).is_ok() && out.flush().is_ok()
}

/// One read from stdin, waiting at most `budget`: `None` on a timeout or an error, and in either
/// case nothing more is coming.
fn read_in(budget: Duration) -> Option<Vec<u8>> {
    let mut poll = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    let ms = budget.as_millis().min(i32::MAX as u128) as i32;
    // SAFETY: one `pollfd`, and the timeout is a plain int.
    let ready = unsafe { libc::poll(&mut poll, 1, ms) };
    if ready <= 0 {
        return None;
    }
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is this function's own memory, of the length given.
    let n = unsafe { libc::read(libc::STDIN_FILENO, buf.as_mut_ptr().cast(), buf.len()) };
    if n <= 0 {
        return None;
    }
    Some(buf[..n as usize].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(term: &str, prog: &str) -> Env {
        Env {
            term: term.into(),
            term_program: prog.into(),
            ..Env::default()
        }
    }

    fn tmux_env(client: &str, pass: Option<bool>) -> Env {
        Env {
            term: "tmux-256color".into(),
            tmux: true,
            client_term: client.into(),
            passthrough: pass,
            ..Env::default()
        }
    }

    /// A stream is wrapped sequence by sequence, so a 4096-byte chunk is a DCS of its own and
    /// no single wrapper grows past the multiplexer's input buffer.
    #[test]
    fn a_stream_is_wrapped_sequence_by_sequence() {
        fn count(hay: &[u8], needle: &[u8]) -> usize {
            hay.windows(needle.len()).filter(|w| *w == needle).count()
        }
        let bytes = crate::term::graphics::image_upload(7, &"A".repeat(9000));
        let wrapped = Proto::KittyPassthrough.wrap_stream(&bytes);
        // 9000 bytes is three chunks, so three wrappers, not one long one.
        assert_eq!(count(&wrapped, b"\x1bPtmux;"), 3, "one DCS per chunk");
        // Every sequence's `ESC _G` is doubled inside its wrapper, never bare outside one.
        assert_eq!(count(&wrapped, b"\x1b\x1b_G"), 3, "each sequence wrapped");
        assert!(
            wrapped.ends_with(b"\x1b\\"),
            "and the last wrapper is closed"
        );
        // An unchanged protocol does not wrap at all.
        assert_eq!(Proto::Kitty.wrap_stream(&bytes), bytes);
    }

    /// Inside tmux the client's own name decides, and passthrough is the gate: over ssh there is
    /// no TERM_PROGRAM, so `client_termname` is the only name the client has.
    #[test]
    fn inside_tmux_the_client_name_and_passthrough_decide() {
        for client in ["xterm-ghostty", "xterm-kitty", "wezterm"] {
            let e = tmux_env(client, Some(true));
            assert_eq!(Proto::of(&e, true), Proto::KittyPassthrough, "{client}");
        }
        let e = tmux_env("xterm-ghostty", Some(false));
        assert_eq!(Proto::of(&e, true), Proto::None, "passthrough off is no");
        let e = tmux_env("xterm", Some(true));
        assert_eq!(
            Proto::of(&e, true),
            Proto::None,
            "nothing before the answer"
        );
        let wrapped = Proto::KittyPassthrough.wrap(KITTY_QUERY);
        assert!(wrapped.starts_with(b"\x1bPtmux;"), "DCS-wrapped, not bare");
        assert_eq!(after_answer(&wrapped, Some(true)), Proto::KittyPassthrough);
        assert_eq!(after_answer(&wrapped, Some(false)), Proto::None);
        assert_eq!(after_answer(&wrapped, None), Proto::None);
        // Outside tmux a name is still just a name: unchanged.
        assert_eq!(Proto::of(&env("xterm-ghostty", ""), true), Proto::Kitty);
    }

    /// The names, on every terminal worth knowing, and the ones this file declines to guess about.
    #[test]
    fn the_families_are_the_names_they_go_by() {
        for (term, prog) in [
            ("xterm-ghostty", ""),
            ("xterm-ghostty", "ghostty"),
            ("xterm-kitty", ""),
            ("xterm-256color", "Ghostty"),
            ("xterm-256color", "WezTerm"),
            ("screen-256color", "rio"),
        ] {
            assert_eq!(
                Proto::of(&env(term, prog), true),
                Proto::Kitty,
                "{term} {prog}"
            );
        }
        // The kitty family's own statement, behind a `TERM` that says otherwise.
        let mut e = env("xterm-256color", "");
        e.kitty_window = true;
        assert_eq!(Proto::of(&e, true), Proto::Kitty);
        // iTerm2, by either name.
        assert_eq!(
            Proto::of(&env("xterm-256color", "iTerm.app"), true),
            Proto::Iterm
        );
        let mut e = env("xterm-256color", "");
        e.lc_terminal = "iTerm2".into();
        assert_eq!(Proto::of(&e, true), Proto::Iterm);
        // And nothing else — Terminal.app, an unknown terminal, a plain `screen`.
        for (term, prog) in [
            ("xterm-256color", "Apple_Terminal"),
            ("xterm-256color", ""),
            ("screen-256color", ""),
            ("dumb", ""),
        ] {
            assert_eq!(
                Proto::of(&env(term, prog), true),
                Proto::None,
                "{term} {prog}"
            );
        }
        // The override that says no is answered before any name is read.
        for (term, prog) in [("xterm-ghostty", ""), ("xterm-256color", "iTerm.app")] {
            assert_eq!(
                Proto::of(&env(term, prog), false),
                Proto::None,
                "{term} {prog} with -images"
            );
        }
    }

    /// Inside tmux one protocol crosses, and only with `allow-passthrough`.
    #[test]
    fn tmux_takes_kitty_only_with_passthrough_and_iterm_never() {
        let mut e = env("xterm-ghostty", "ghostty");
        e.tmux = true;
        // Nobody asked tmux: the honest answer is nothing.
        assert_eq!(Proto::of(&e, true), Proto::None);
        e.passthrough = Some(false);
        assert_eq!(Proto::of(&e, true), Proto::None);
        e.passthrough = Some(true);
        assert_eq!(Proto::of(&e, true), Proto::KittyPassthrough);
        // iTerm2's protocol has no passthrough: inside tmux the answer is none, whatever tmux said.
        let mut i = env("xterm-256color", "iTerm.app");
        i.tmux = true;
        i.passthrough = Some(true);
        assert_eq!(Proto::of(&i, true), Proto::None);
        // And outside tmux the setting is not consulted at all.
        let mut d = env("xterm-ghostty", "");
        d.passthrough = Some(true);
        assert_eq!(Proto::of(&d, true), Proto::Kitty);
    }

    /// The wrapper is tmux's, byte for byte: an un-doubled inner `ESC` would end it early.
    #[test]
    fn a_wrapped_sequence_doubles_every_escape_inside_it() {
        let seq = b"\x1b_Ga=t,i=9;AAAA\x1b\\";
        let wrapped = Proto::KittyPassthrough.wrap(seq);
        assert!(wrapped.starts_with(b"\x1bPtmux;"));
        assert!(wrapped.ends_with(b"\x1b\\"));
        let inner = &wrapped[7..wrapped.len() - 2];
        assert_eq!(inner, b"\x1b\x1b_Ga=t,i=9;AAAA\x1b\x1b\\");
        // The escape count: two in the sequence, four inside the wrapper, two for the wrapper.
        assert_eq!(wrapped.iter().filter(|b| **b == 0x1b).count(), 6);
        // A direct terminal gets the bytes as they are; a terminal that cannot read them gets
        // nothing at all rather than text typed at the prompt.
        assert_eq!(Proto::Kitty.wrap(seq), seq);
        assert_eq!(Proto::Iterm.wrap(seq), seq);
        assert!(Proto::None.wrap(seq).is_empty());
        // A wrapped sequence un-doubles back to the original — the property tmux's own parser
        // applies, checked here so a change to `wrap` cannot quietly break it.
        let unwrapped: Vec<u8> = inner
            .iter()
            .enumerate()
            .filter(|(i, b)| !(**b == 0x1b && inner.get(i + 1) == Some(&0x1b)))
            .map(|(_, b)| *b)
            .collect();
        assert_eq!(unwrapped, seq);
    }

    /// The reply parser, on the shapes a terminal really sends.
    #[test]
    fn a_reply_is_ok_or_a_named_refusal_and_anything_else_is_not_an_answer() {
        assert_eq!(kitty_answered(b"\x1b_Gi=107;OK\x1b\\"), Some(true));
        assert_eq!(
            kitty_answered(b"\x1b_Gi=107;ENOTSUP:...\x1b\\"),
            Some(false)
        );
        // Somebody else's id, and a keystroke: no answer, which the caller reads as "no".
        assert_eq!(kitty_answered(b"\x1b_Gi=9;OK\x1b\\"), None);
        assert_eq!(kitty_answered(b"a"), None);
        assert_eq!(kitty_answered(b""), None);
        // The reply recognised before its terminator has arrived is not yet an answer.
        assert_eq!(kitty_answered(b"\x1b_Gi=107;OK"), None);
        // And a keystroke typed after the answer is the caller's to keep, not the reply's.
        let (what, end) = kitty_reply_span(b"\x1b_Gi=107;OK\x1b\\hi").unwrap();
        assert!(what);
        assert_eq!(&b"\x1b_Gi=107;OK\x1b\\hi"[end..], b"hi");
    }
}
