//! The desktop notification: what to say, which spelling the terminal acts on, and what it
//! answers when the notice is clicked.
//!
//! Three spellings, and the ladder is about terminals that **act**, not terminals that parse.
//! OSC 99 (kitty) carries an id, buttons and the click reported back to the program; OSC 777
//! (urxvt and the family built on it) carries a title and a body; OSC 9 carries one line and is
//! what every other terminal takes. Ghostty 1.4 parses OSC 99 and does nothing with it, so a 99
//! sent there is a notification that never appears at all — which is why 99 is sent only to the
//! one terminal known to show it, and Ghostty gets OSC 9.
//!
//! A notice is chunked because every terminal caps a single escape sequence: the spec allows
//! 2048 bytes of payload per frame, and `d=0` holds the display back until the last frame says
//! `d=1`. Everything the notice carries is a session's words, so every piece is stripped of the
//! control characters an escape sequence would read as structure — an `ESC` in a model's reply
//! must not end the sequence and start another one.

use super::features::Features;
use super::terminal::base64;

/// The biggest payload the spec allows in one frame, in bytes before any encoding.
const MAX_PAYLOAD: usize = 2048;

/// The character that separates the buttons in the `buttons` payload: U+2028, LINE SEPARATOR.
const BUTTON_SEP: char = '\u{2028}';

/// The longest line OSC 9 can carry here. It has no body of its own, so title and body share
/// the one line, and a notification that filled a screen is not a notification.
const OSC9_MAX: usize = 240;

/// The spelling a terminal is known to act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotifyVia {
    /// Nothing: this terminal is not known to take a desktop notification.
    #[default]
    None,
    /// `OSC 9 ; text BEL` — one line, no id, and nothing ever comes back.
    Osc9,
    /// `OSC 777 ; notify ; title ; body BEL` — urxvt, Konsole, and what copied them.
    Osc777,
    /// OSC 99: an id, buttons, and the click reported back to the program.
    Osc99,
}

/// What to say, and what a click on it should do.
///
/// The builder holds no bytes: [`Notice::frames`] turns it into the sequences one terminal
/// receives, and [`Features::notify_via`] decides which of those spellings that is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Notice {
    /// The line a plain terminal shows. A notice with no title shows its body instead.
    pub title: String,
    /// The detail under the title, and the whole message where there is only one line.
    pub body: String,
    /// Our own `i=`. The terminal carries it back in its reply, which is what matches a click
    /// to the notice it was sent for rather than to whatever was asked last.
    pub id: Option<String>,
    /// The buttons, in the order the terminal shows them. A click on the first answers `1`.
    pub buttons: Vec<String>,
    /// Ask for the click to come back to the program (`a=report`).
    pub report: bool,
    /// Ask the terminal to focus this window when the notice is clicked (`a=focus`, the default
    /// the spec gives, spelled here so a notice that wants neither is honest about it).
    pub focus: bool,
    /// Say it only when this window is not the one being looked at (`o=unfocused`), which is the
    /// terminal's own half of a rule the caller usually applies as well.
    pub when_unfocused: bool,
    /// The application name (`f=`), for the terminal's own notification filter.
    pub app: Option<String>,
}

impl Notice {
    /// A titled notice: the line, and the detail under it.
    pub fn new(title: impl Into<String>, body: impl Into<String>) -> Notice {
        Notice {
            title: title.into(),
            body: body.into(),
            focus: true,
            ..Notice::default()
        }
    }

    /// One line and nothing else: what a terminal with no title field shows, and what the
    /// older [`super::terminal::Terminal::notify`] said.
    pub fn line(text: impl Into<String>) -> Notice {
        Notice {
            body: text.into(),
            focus: true,
            ..Notice::default()
        }
    }

    /// The `i=` this notice goes out with, or `None` when it goes out with none. It is not
    /// always `id`: the identifier's own character set drops what is not in it, and a caller that
    /// wants its reply back has to remember the id the terminal was actually given, not the one
    /// it asked for.
    pub fn wire_id(&self) -> Option<String> {
        self.id.as_deref().and_then(clean_id)
    }

    /// The notice as whole escape sequences, in the order they must be written. A multiplexer
    /// wraps each of them separately — see [`super::proto::wrap_tmux`] and
    /// [`super::terminal::Terminal::notify_about`].
    pub fn frames(&self, via: NotifyVia) -> Vec<Vec<u8>> {
        match via {
            NotifyVia::None => Vec::new(),
            NotifyVia::Osc9 => self.osc9(),
            NotifyVia::Osc777 => self.osc777(),
            NotifyVia::Osc99 => self.osc99(),
        }
    }

    /// The one line this notice says: the title and the body on it, which is what OSC 9 carries
    /// and what a program with no toast to put shows instead of one.
    pub fn text_line(&self) -> String {
        let title = one_line(&self.title, 120);
        let body = one_line(&self.body, OSC9_MAX);
        match (title.is_empty(), body.is_empty()) {
            (true, true) => String::new(),
            (true, false) => body,
            (false, true) => title,
            (false, false) => format!("{title}: {body}"),
        }
    }

    /// The frames that take a notice the terminal still shows off the screen: the ask was
    /// settled in the program, so the toast has nothing left to ask.
    ///
    /// Only OSC 99 can. OSC 9 and OSC 777 carry no id, so a program that wanted its notification
    /// back has no handle on it and says nothing rather than guessing at someone else's.
    pub fn close_frames(id: &str, via: NotifyVia) -> Vec<Vec<u8>> {
        match via {
            NotifyVia::Osc99 => clean_id(id)
                .map(|id| format!("\x1b]99;i={id}:p=close;\x1b\\"))
                .into_iter()
                .map(|s| s.into_bytes())
                .collect(),
            _ => Vec::new(),
        }
    }

    /// OSC 99: metadata, then one payload per frame, the last one saying the notice is done.
    fn osc99(&self) -> Vec<Vec<u8>> {
        let mut meta = String::new();
        if let Some(id) = self.wire_id() {
            add_meta(&mut meta, &format!("i={id}"));
        }
        // `a` is spelled only when it is not the default the spec gives (`focus`): a report, or
        // focus turned off. Silence is the default, and a key nobody needs is noise on the wire.
        if self.report || !self.focus {
            let mut a = String::from("a=");
            if self.report {
                a.push_str("report,");
            }
            a.push_str(if self.focus { "focus" } else { "-focus" });
            add_meta(&mut meta, &a);
        }
        if self.when_unfocused {
            add_meta(&mut meta, "o=unfocused");
        }
        if let Some(app) = self.app.as_deref().map(safe_text).filter(|a| !a.is_empty()) {
            add_meta(&mut meta, &format!("f={}", base64(app.as_bytes())));
        }
        let mut parts: Vec<(&str, String)> = Vec::new();
        for t in chunks(&safe_text(&self.title)) {
            parts.push(("title", t));
        }
        for t in chunks(&safe_text(&self.body)) {
            parts.push(("body", t));
        }
        let buttons: Vec<String> = self
            .buttons
            .iter()
            .map(|b| safe_text(b))
            .filter(|b| !b.is_empty())
            .collect();
        if !buttons.is_empty() {
            for t in chunks(&buttons.join(&BUTTON_SEP.to_string())) {
                parts.push(("buttons", t));
            }
        }
        let last = parts.len();
        parts
            .into_iter()
            .enumerate()
            .map(|(i, (p, text))| {
                let mut m = meta.clone();
                add_meta(&mut m, &format!("p={p}"));
                add_meta(&mut m, if i + 1 == last { "d=1" } else { "d=0" });
                format!("\x1b]99;{m};{text}\x1b\\").into_bytes()
            })
            .collect()
    }

    /// `OSC 777;notify;title;body` — the urxvt spelling, one frame, no id and no reply.
    fn osc777(&self) -> Vec<Vec<u8>> {
        let title = one_line(&self.title, 120);
        let body = one_line(&self.body, OSC9_MAX);
        if title.is_empty() && body.is_empty() {
            return Vec::new();
        }
        let title = if title.is_empty() {
            body.clone()
        } else {
            title
        };
        vec![format!("\x1b]777;notify;{title};{body}\x07").into_bytes()]
    }

    /// `OSC 9;text` — one line, and the only spelling every terminal with `notify` takes.
    fn osc9(&self) -> Vec<Vec<u8>> {
        let line = self.text_line();
        if line.is_empty() {
            return Vec::new();
        }
        vec![format!("\x1b]9;{line}\x07").into_bytes()]
    }
}

/// The terminal that acts on OSC 99 today: kitty, by any of the names it gives itself — and
/// only kitty. Ghostty and WezTerm speak the kitty *graphics* protocol (`proto::paste_family`
/// counts them) and parse 99 without acting on it, so counting them here would trade a
/// notification that appears for one that does not. Our Ghostty fork will add the acting half;
/// when it does, this is the one list to say so.
pub fn acts_on_99(env: &crate::term::proto::Env) -> bool {
    let names = if env.tmux {
        [&env.client_term, &env.client_type]
    } else {
        [&env.term, &env.term_program]
    };
    (env.kitty_window && !env.tmux)
        || names
            .iter()
            .any(|n| n.to_ascii_lowercase().contains("kitty"))
}

/// The terminals that spell a notification OSC 777: urxvt invented it and Konsole kept it. They
/// name themselves only in `TERM`.
pub fn acts_on_777(env: &crate::term::proto::Env) -> bool {
    let term = env.term.to_ascii_lowercase();
    term.starts_with("rxvt") || term.contains("konsole")
}

/// Payload text: valid UTF-8 with none of the C0 and C1 controls, which is what the spec calls
/// escape-code safe, and without the button separator — a U+2028 in a model's sentence would
/// otherwise split a second button out of it.
fn safe_text(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() && *c != BUTTON_SEP)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Payload text for the one-line spellings, which also have no structure a semicolon should be
/// read as: it becomes a comma, as [`super::terminal::Terminal::notify`] has always done.
fn one_line(text: &str, max: usize) -> String {
    safe_text(text)
        .replace(';', ",")
        .chars()
        .take(max)
        .collect::<String>()
        .trim()
        .to_string()
}

/// The `i=` an id may be: the identifier's own character set, capped. `0` is the id a terminal
/// uses when the program sent none, so a program must not take it for itself.
///
/// What is outside the set is dropped rather than cut the id short: an id that loses its tail can
/// collide with its neighbour — `pk/44850199` and `pk/44850200` both cut to `pk` — and a reply
/// that names the wrong notice opens the wrong card. Dropping keeps the separator's own guarantee
/// as well: no `;`, `:` or escape survives to smuggle a second meta key into the frame.
pub(crate) fn clean_id(id: &str) -> Option<String> {
    let clean: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '.'))
        .take(64)
        .collect();
    (!clean.is_empty() && clean != "0").then_some(clean)
}

/// A payload cut into frames at the spec's limit, on character boundaries: cutting a UTF-8
/// sequence in half would arrive as a different character.
fn chunks(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    if text.len() <= MAX_PAYLOAD {
        return vec![text.to_string()];
    }
    let mut out = Vec::new();
    let mut start = 0;
    for (i, ch) in text.char_indices() {
        if i + ch.len_utf8() - start > MAX_PAYLOAD {
            out.push(text[start..i].to_string());
            start = i;
        }
    }
    out.push(text[start..].to_string());
    out
}

/// One more `key=value` on the metadata, colon separated.
fn add_meta(meta: &mut String, kv: &str) {
    if !meta.is_empty() {
        meta.push(':');
    }
    meta.push_str(kv);
}

impl Features {
    /// The notification spelling this terminal is known to act on — derived rather than stored,
    /// so a `notify` that is off and a spelling that is on cannot both be true.
    pub fn notify_via(&self) -> NotifyVia {
        if !self.notify {
            return NotifyVia::None;
        }
        if self.notify99 {
            NotifyVia::Osc99
        } else if self.notify777 {
            NotifyVia::Osc777
        } else {
            NotifyVia::Osc9
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn say() -> Notice {
        Notice {
            title: "letibot".into(),
            body: "seat-2 wants git push origin ik/flaky".into(),
            id: Some("lb-abc-1".into()),
            buttons: vec!["Open".into()],
            report: true,
            focus: true,
            when_unfocused: true,
            app: Some("letibot".into()),
        }
    }

    fn text(frames: &[Vec<u8>]) -> Vec<String> {
        frames
            .iter()
            .map(|f| String::from_utf8(f.clone()).unwrap())
            .collect()
    }

    #[test]
    fn osc99_is_a_titled_chunk_a_body_chunk_and_a_button_chunk_the_last_of_which_is_done() {
        let got = text(&say().frames(NotifyVia::Osc99));
        assert_eq!(
            got,
            vec![
                "\x1b]99;i=lb-abc-1:a=report,focus:o=unfocused:f=bGV0aWJvdA==:p=title:d=0;letibot\x1b\\",
                "\x1b]99;i=lb-abc-1:a=report,focus:o=unfocused:f=bGV0aWJvdA==:p=body:d=0;seat-2 wants git push origin ik/flaky\x1b\\",
                "\x1b]99;i=lb-abc-1:a=report,focus:o=unfocused:f=bGV0aWJvdA==:p=buttons:d=1;Open\x1b\\",
            ]
        );
    }

    #[test]
    fn the_buttons_are_one_payload_separated_by_the_line_separator() {
        let mut n = say();
        n.buttons = vec!["Allow".into(), "Deny".into(), "Open".into()];
        let got = text(&n.frames(NotifyVia::Osc99));
        assert!(
            got[2].ends_with(";Allow\u{2028}Deny\u{2028}Open\x1b\\"),
            "{}",
            got[2]
        );
    }

    #[test]
    fn the_last_frame_alone_says_the_notice_is_done() {
        let mut n = say();
        n.buttons.clear();
        let got = text(&n.frames(NotifyVia::Osc99));
        assert_eq!(got.len(), 2);
        assert!(got[0].contains(":d=0;"), "{}", got[0]);
        assert!(got[1].ends_with(":d=1;seat-2 wants git push origin ik/flaky\x1b\\"));
    }

    #[test]
    fn a_long_body_is_several_frames_and_none_of_them_passes_the_payload_limit() {
        let mut n = Notice::line("x".repeat(5000));
        n.id = Some("lb-long".into());
        let got = text(&n.frames(NotifyVia::Osc99));
        assert_eq!(got.len(), 3, "2048 + 2048 + 904");
        for f in &got {
            // The payload is the text, not the string terminator that closes the sequence: the
            // limit is on what the notice carries.
            let payload = f.split(';').nth(2).unwrap();
            let payload = payload.strip_suffix("\x1b\\").unwrap_or(payload);
            assert!(payload.len() <= MAX_PAYLOAD, "{} bytes", payload.len());
        }
        assert!(got[0].contains(":d=0;") && got[1].contains(":d=0;") && got[2].contains(":d=1;"));
    }

    #[test]
    fn a_long_body_is_cut_on_a_character_boundary_not_through_one() {
        let mut n = Notice::line("é".repeat(1500)); // 3000 bytes, two frames
        n.id = Some("lb-utf8".into());
        let got = text(&n.frames(NotifyVia::Osc99));
        let joined: String = got
            .iter()
            .map(|f| f.split(';').nth(2).unwrap().trim_end_matches("\x1b\\"))
            .collect();
        assert_eq!(
            joined,
            "é".repeat(1500),
            "the frames rejoin to what was said"
        );
    }

    #[test]
    fn an_escape_or_a_bell_in_the_text_never_reaches_the_wire() {
        let mut n = Notice::new("letibot", "push?\x1b]99;p=close;\x07 now");
        n.id = Some("lb-x".into());
        let got = text(&n.frames(NotifyVia::Osc99));
        let body = got.last().unwrap();
        assert_eq!(
            body, "\x1b]99;i=lb-x:p=body:d=1;push?]99;p=close; now\x1b\\",
            "the controls are gone; the text cannot end its own sequence"
        );
    }

    #[test]
    fn a_line_separator_in_the_text_cannot_split_a_second_button() {
        let mut n = Notice::new("t", format!("one{}two", BUTTON_SEP));
        n.buttons = vec!["Open".into()];
        let got = text(&n.frames(NotifyVia::Osc99));
        assert!(got[1].ends_with(";onetwo\x1b\\"), "{}", got[1]);
        assert_eq!(got.last().unwrap().matches(BUTTON_SEP).count(), 0);
    }

    #[test]
    fn an_id_is_the_identifier_set_and_never_zero() {
        assert_eq!(clean_id("lb-1_2.3+x").as_deref(), Some("lb-1_2.3+x"));
        assert_eq!(clean_id("0"), None, "0 is the terminal's own id for no id");
        assert_eq!(
            clean_id("semi;colon\x1b").as_deref(),
            Some("semicolon"),
            "the separators that end a payload or open a meta key do not survive"
        );
        assert_eq!(
            clean_id("pk/44850199").as_deref(),
            Some("pk44850199"),
            "a slash costs a character, not the tail that tells two ids apart"
        );
        assert_eq!(clean_id("  "), None);
        assert_eq!(clean_id(&"z".repeat(200)).unwrap().len(), 64);
    }

    #[test]
    fn without_an_id_a_report_is_not_asked_for_because_it_could_not_be_matched() {
        // The caller that wants the click back sends an id. Without one the terminal answers
        // `i=0`, which names nothing, so `report` would only invite a reply nobody owns.
        let mut n = Notice::new("letibot", "body");
        n.report = true;
        let got = text(&n.frames(NotifyVia::Osc99));
        assert!(got[0].contains("a=report,focus:"), "{}", got[0]);
        assert!(!got[0].contains("i="), "{}", got[0]);
    }

    #[test]
    fn the_default_actions_are_left_unspoken_because_the_spec_already_gives_them() {
        let got = text(&Notice::new("t", "b").frames(NotifyVia::Osc99));
        assert!(got[0].starts_with("\x1b]99;p=title:d=0;"), "{}", got[0]);
        let off = text(&{
            let mut n = Notice::new("t", "b");
            n.focus = false;
            n.frames(NotifyVia::Osc99)
        });
        assert!(off[0].contains("a=-focus"), "{}", off[0]);
    }

    #[test]
    fn osc777_is_one_frame_of_title_and_body() {
        let got = text(&say().frames(NotifyVia::Osc777));
        assert_eq!(
            got,
            vec!["\x1b]777;notify;letibot;seat-2 wants git push origin ik/flaky\x07"]
        );
        let only_body = text(&Notice::line("done").frames(NotifyVia::Osc777));
        assert_eq!(only_body, vec!["\x1b]777;notify;done;done\x07"]);
    }

    #[test]
    fn osc9_is_one_line_and_a_semicolon_becomes_a_comma() {
        let got = text(&say().frames(NotifyVia::Osc9));
        assert_eq!(
            got,
            vec!["\x1b]9;letibot: seat-2 wants git push origin ik/flaky\x07"]
        );
        assert_eq!(
            say().text_line(),
            "letibot: seat-2 wants git push origin ik/flaky",
            "the line a program shows without a toast is the one OSC 9 carries"
        );
        assert_eq!(Notice::default().text_line(), "");
        let mut n = Notice::line("allow; then what");
        n.id = Some("lb-x".into());
        assert_eq!(
            text(&n.frames(NotifyVia::Osc9)),
            vec!["\x1b]9;allow, then what\x07"]
        );
    }

    #[test]
    fn nothing_to_say_is_no_bytes_at_all() {
        for via in [NotifyVia::Osc9, NotifyVia::Osc777, NotifyVia::Osc99] {
            assert!(Notice::default().frames(via).is_empty(), "{via:?}");
        }
    }

    #[test]
    fn a_notice_that_is_closed_is_a_close_frame_and_only_ever_under_osc99() {
        assert_eq!(
            text(&Notice::close_frames("lb-abc-1", NotifyVia::Osc99)),
            vec!["\x1b]99;i=lb-abc-1:p=close;\x1b\\"]
        );
        assert!(Notice::close_frames("lb-abc-1", NotifyVia::Osc9).is_empty());
        assert!(Notice::close_frames("lb-abc-1", NotifyVia::Osc777).is_empty());
        assert!(Notice::close_frames("0", NotifyVia::Osc99).is_empty());
    }

    #[test]
    fn only_kitty_is_told_about_99_and_urxvt_and_konsole_about_777() {
        use crate::term::proto::Env;
        let direct = |term: &str, prog: &str| {
            let env = Env {
                term: term.into(),
                term_program: prog.into(),
                ..Env::default()
            };
            (acts_on_99(&env), acts_on_777(&env))
        };
        assert_eq!(direct("xterm-kitty", ""), (true, false));
        assert_eq!(direct("xterm-256color", "kitty"), (true, false));
        assert_eq!(
            direct("xterm-ghostty", "ghostty"),
            (false, false),
            "Ghostty parses 99 and shows nothing"
        );
        assert_eq!(direct("rxvt-unicode-256color", ""), (false, true));
        assert_eq!(direct("xterm-konsole-256color", ""), (false, true));
        assert_eq!(direct("xterm-256color", "WezTerm"), (false, false));
        // Behind tmux the client's own name is the only one there is.
        let client = |name: &str| {
            acts_on_99(&Env {
                term: "tmux-256color".into(),
                tmux: true,
                client_term: name.into(),
                ..Env::default()
            })
        };
        assert!(client("xterm-kitty"));
        assert!(!client("xterm-ghostty"));
    }

    #[test]
    fn the_spelling_follows_the_switches_and_a_notify_that_is_off_spells_nothing() {
        let f = Features::ALL;
        assert_eq!(
            f.notify_via(),
            NotifyVia::Osc99,
            "`all` insists on the richest one"
        );
        let f = Features {
            notify99: false,
            notify777: true,
            ..Features::ALL
        };
        assert_eq!(f.notify_via(), NotifyVia::Osc777);
        let f = Features {
            notify99: false,
            notify777: false,
            ..Features::ALL
        };
        assert_eq!(f.notify_via(), NotifyVia::Osc9);
        let f = Features {
            notify: false,
            notify99: true,
            ..Features::ALL
        };
        assert_eq!(f.notify_via(), NotifyVia::None, "no notify, no spelling");
        assert_eq!(Features::default().notify_via(), NotifyVia::None);
    }
}
