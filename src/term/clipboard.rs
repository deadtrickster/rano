//! The terminal's own clipboard over kitty's protocol (OSC 5522) and its paste events
//! (`?5522`): on a paste the terminal lists what the clipboard holds, and the program reads the
//! type it wants. The bytes cross ssh and tmux, so a picture on the person's machine arrives here.
//!
//! The mode belongs to the terminal's whole window, not to a tmux pane: left on by a pane that is
//! not in front it turns every other pane's paste into OSC bytes, so it is on only while focused.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::decode::find;
use super::proto::Proto;
use super::terminal::base64;

/// The private mode that turns a paste into a listing.
pub const PASTE_EVENTS: u16 = 5522;

/// `Paste event`, in base64: the name the protocol asks a one-time password to be used under.
const PASTE_EVENT_NAME: &str = "UGFzdGUgZXZlbnQ=";

/// What a packet says about the read it belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ClipStatus {
    /// The read is served; its data follows.
    Ok,
    /// One chunk of one type.
    Data,
    /// The last packet of a read.
    Done,
    /// The read is refused, by the protocol's own word: `EPERM`, `EBUSY`, `ENOSYS`.
    Error(String),
}

/// One OSC 5522 read packet from the terminal, its payload decoded.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClipPacket {
    pub status: ClipStatus,
    /// The type `data` is a chunk of; `.` is the listing of types.
    pub mime: Option<String>,
    /// The one-time password of a paste event, still in base64: it is only ever sent back.
    pub pw: Option<String>,
    /// The id the read was sent under. A paste event has none.
    pub id: Option<String>,
    /// The paste came from the primary selection.
    pub primary: bool,
    pub data: Vec<u8>,
}

impl ClipPacket {
    /// The types a listing packet names, or `None` for a packet that is not a listing.
    pub fn listing(&self) -> Option<Vec<String>> {
        (self.status == ClipStatus::Data && self.mime.as_deref() == Some(".")).then(|| {
            String::from_utf8_lossy(&self.data)
                .split_whitespace()
                .map(str::to_string)
                .collect()
        })
    }

    /// `5522;metadata;payload`, read. `None` for a packet that is not about a read.
    pub(crate) fn parse(body: &[u8]) -> Option<ClipPacket> {
        let body = body.strip_prefix(b"5522;")?;
        let (meta, payload) = match body.iter().position(|c| *c == b';') {
            Some(at) => (&body[..at], &body[at + 1..]),
            None => (body, &body[body.len()..]),
        };
        let mut p = ClipPacket {
            status: ClipStatus::Ok,
            mime: None,
            pw: None,
            id: None,
            primary: false,
            data: Vec::new(),
        };
        let (mut read, mut status) = (false, None);
        for field in std::str::from_utf8(meta).ok()?.split(':') {
            let (key, value) = field.split_once('=')?;
            match key {
                "type" => read = value == "read",
                "status" => status = Some(value),
                "mime" => p.mime = String::from_utf8(unbase64(value.as_bytes())?).ok(),
                // Sent back verbatim inside an escape sequence, so nothing but base64 is kept.
                "pw" if unbase64(value.as_bytes()).is_some() => p.pw = Some(value.to_string()),
                "id" => p.id = Some(value.to_string()),
                "loc" => p.primary = value == "primary",
                _ => {}
            }
        }
        if !read {
            return None;
        }
        p.status = match status? {
            "OK" => ClipStatus::Ok,
            "DATA" => ClipStatus::Data,
            "DONE" => ClipStatus::Done,
            other => ClipStatus::Error(other.to_string()),
        };
        // Corrupt data must not pass for a shorter picture.
        match unbase64(payload) {
            Some(data) => p.data = data,
            None => p.status = ClipStatus::Error("EINVAL".into()),
        }
        Some(p)
    }
}

/// One read of the terminal's clipboard: a single type, answered under `id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipRead {
    pub mime: String,
    /// The paste event's password, as it arrived. With it the terminal does not ask the person.
    pub pw: Option<String>,
    /// Letters, digits and `-_+.` only: a terminal drops anything else.
    pub id: String,
    pub primary: bool,
}

impl ClipRead {
    /// The request, unwrapped.
    pub(crate) fn sequence(&self) -> Vec<u8> {
        let mut s = String::from("\x1b]5522;type=read");
        if self.primary {
            s.push_str(":loc=primary");
        }
        s.push_str(&format!(":id={}", self.id));
        if let Some(pw) = &self.pw {
            s.push_str(&format!(":pw={pw}:name={PASTE_EVENT_NAME}"));
        }
        s.push_str(&format!(";{}\x1b\\", base64(self.mime.as_bytes())));
        s.into_bytes()
    }
}

/// Strict base64: the standard alphabet, padded, `None` for anything else.
fn unbase64(b: &[u8]) -> Option<Vec<u8>> {
    if !b.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(b.len() / 4 * 3);
    let last = (b.len() / 4).wrapping_sub(1);
    for (i, quad) in b.chunks(4).enumerate() {
        let pad = quad.iter().rev().take_while(|c| **c == b'=').count();
        if pad > 2 || (pad > 0 && i != last) {
            return None;
        }
        let mut n = 0u32;
        for c in &quad[..4 - pad] {
            let v = match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            };
            n = (n << 6) | u32::from(v);
        }
        n <<= 6 * pad as u32;
        out.extend_from_slice(&n.to_be_bytes()[1..4 - pad]);
    }
    Some(out)
}

/// What the terminal said about the mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Spoken {
    /// Not asked, or the answer was lost on its way to another pane.
    Unknown,
    Yes,
    No,
}

/// The mode, as it follows the focus: what to write at each step, and whether it is on.
#[derive(Debug)]
pub(crate) struct PasteEvents {
    /// The host reads paste events and the terminal is one that may send them.
    wanted: bool,
    /// The way to the terminal: bare, or wrapped for tmux, which knows neither the mode nor the OSC.
    route: Proto,
    focused: bool,
    spoken: Spoken,
    /// Shared with the panic hook, which must know whether there is a mode to take back.
    on: Arc<AtomicBool>,
}

impl PasteEvents {
    pub(crate) fn new(wanted: bool, tmux: bool, focused: bool) -> PasteEvents {
        PasteEvents {
            wanted,
            route: if tmux {
                Proto::KittyPassthrough
            } else {
                Proto::Kitty
            },
            focused,
            spoken: Spoken::Unknown,
            on: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn on_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.on)
    }

    /// What to write now: the question while the answer is unknown, the mode once it is yes.
    /// Nothing while unfocused, when tmux would hand the answer to another pane.
    pub(crate) fn arm(&mut self) -> Vec<u8> {
        if !self.wanted || !self.focused {
            return Vec::new();
        }
        match self.spoken {
            Spoken::No => Vec::new(),
            // The status report is the fence: every terminal answers it, so an answer to it alone
            // is a no. Not the device attributes, whose reply tmux keeps.
            Spoken::Unknown => {
                let mut out = self.wrap(format!("\x1b[?{PASTE_EVENTS}$p").as_bytes());
                out.extend(self.wrap(b"\x1b[5n"));
                out
            }
            Spoken::Yes => {
                self.on.store(true, Ordering::Relaxed);
                self.wrap(format!("\x1b[?{PASTE_EVENTS}h").as_bytes())
            }
        }
    }

    /// The focus moved.
    pub(crate) fn focus(&mut self, focused: bool) -> Vec<u8> {
        self.focused = focused;
        if focused {
            self.arm()
        } else {
            disarm(&self.on, self.route)
        }
    }

    /// The terminal came back from the shell with the person in front of it.
    pub(crate) fn resumed(&mut self) -> Vec<u8> {
        self.focus(true)
    }

    /// The terminal reported on a mode: 0 is unknown to it and 4 is off for good.
    pub(crate) fn mode_report(&mut self, mode: u16, setting: u8) -> Vec<u8> {
        if mode != PASTE_EVENTS || self.spoken != Spoken::Unknown {
            return Vec::new();
        }
        if matches!(setting, 1..=3) {
            self.spoken = Spoken::Yes;
            self.arm()
        } else {
            self.spoken = Spoken::No;
            Vec::new()
        }
    }

    /// The fence: with no mode report before it there is none coming.
    pub(crate) fn fence(&mut self) {
        if self.spoken == Spoken::Unknown {
            self.spoken = Spoken::No;
        }
    }

    /// `seq` as the terminal must receive it.
    pub(crate) fn wrap(&self, seq: &[u8]) -> Vec<u8> {
        self.route.wrap(seq)
    }

    pub(crate) fn route(&self) -> Proto {
        self.route
    }
}

/// The mode taken back, once, when it is on.
pub(crate) fn disarm(on: &AtomicBool, route: Proto) -> Vec<u8> {
    if on.swap(false, Ordering::Relaxed) {
        route.wrap(format!("\x1b[?{PASTE_EVENTS}l").as_bytes())
    } else {
        Vec::new()
    }
}

/// `raw` without the terminal's answers to this program: the clipboard's packets, the mode report
/// and the fence. A program in a pane asked for none of them and would read them as typing.
pub(crate) fn without_answers(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let rest = &raw[i..];
        // A paste's own text is content, whatever it spells.
        if rest.starts_with(b"\x1b[200~") {
            let n = find(rest, b"\x1b[201~").map_or(rest.len(), |k| k + 6);
            out.extend_from_slice(&rest[..n]);
            i += n;
            continue;
        }
        match super::decode::answer_len(rest) {
            Some(n) => i += n,
            None => {
                out.push(raw[i]);
                i += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::{Event, decode, decode::decode_prefix};

    /// The bytes a tmux 3.6 pane read, recorded on lab2x1: Ghostty's mode report and paste event.
    const RECORDED: &[u8] = include_bytes!("testdata/paste-5522-tmux.bin");

    fn packets(b: &[u8]) -> Vec<ClipPacket> {
        decode(b)
            .into_iter()
            .map(|e| match e {
                Event::Clipboard(p) => p,
                other => panic!("not a clipboard packet: {other:?}"),
            })
            .collect()
    }

    #[test]
    fn the_recorded_paste_event_is_a_report_and_three_packets() {
        let events = decode(RECORDED);
        assert_eq!(
            events[0],
            Event::ModeReport {
                mode: PASTE_EVENTS,
                setting: 2
            }
        );
        let Event::Clipboard(ok) = &events[1] else {
            panic!("{:?}", events[1])
        };
        assert_eq!(ok.status, ClipStatus::Ok);
        assert_eq!(ok.pw.as_deref(), Some("c2VjcmV0"));
        let Event::Clipboard(list) = &events[2] else {
            panic!("{:?}", events[2])
        };
        assert_eq!(
            list.listing(),
            Some(vec!["image/png".to_string(), "text/plain".to_string()])
        );
        let Event::Clipboard(done) = &events[3] else {
            panic!("{:?}", events[3])
        };
        assert_eq!(done.status, ClipStatus::Done);
        assert_eq!(events.len(), 4, "nothing typed: {events:?}");
    }

    /// tmux spells `ESC ]` as Alt+] for a pane that asked for extended keys, in either format.
    #[test]
    fn a_re_encoded_introducer_is_the_same_packet() {
        let plain = packets(b"\x1b]5522;type=read:status=DATA:mime=Lg==;aW1hZ2UvcG5n\x1b\\");
        assert_eq!(plain[0].listing(), Some(vec!["image/png".to_string()]));
        for spelt in [
            // Recorded, second line of the survey's proof.
            &b"\x1b[93;3u5522;type=read:status=DATA:mime=Lg==;aW1hZ2UvcG5n\x1b\\"[..],
            b"\x1b[93;3u5522;type=read:status=DATA:mime=Lg==;aW1hZ2UvcG5n\x1b[92;3u",
            b"\x1b[27;3;93~5522;type=read:status=DATA:mime=Lg==;aW1hZ2UvcG5n\x1b[27;3;92~",
            b"\x1b]5522;type=read:status=DATA:mime=Lg==;aW1hZ2UvcG5n\x07",
        ] {
            assert_eq!(packets(spelt), plain, "{}", spelt.escape_ascii());
        }
        // Alt+] on its own is still a key, and so is what is typed after it.
        assert_eq!(decode(b"\x1b[93;3ux").len(), 2);
    }

    #[test]
    fn a_packet_split_anywhere_is_carried_and_types_nothing() {
        for whole in [
            &b"\x1b]5522;type=read:status=DATA:mime=aW1hZ2UvcG5n:id=r1;AAEC\x1b\\"[..],
            b"\x1b[93;3u5522;type=read:status=DATA:mime=aW1hZ2UvcG5n:id=r1;AAEC\x1b\\",
        ] {
            let want = packets(whole);
            assert_eq!(want[0].data, vec![0, 1, 2]);
            // From 2: a lone ESC, and a bare re-encoded introducer, are `Terminal::events`' wait.
            for at in 2..whole.len() {
                if &whole[..at] == b"\x1b[93;3u" {
                    continue;
                }
                let (first, used) = decode_prefix(&whole[..at], false);
                assert!(first.is_empty() && used == 0, "split at {at}: {first:?}");
            }
        }
    }

    #[test]
    fn corrupt_data_is_an_error_and_not_a_shorter_picture() {
        for payload in ["AAE", "AA=C", "A A=", "====", "AA==AAEC"] {
            let p = packets(
                format!("\x1b]5522;type=read:status=DATA:mime=Lg==;{payload}\x1b\\").as_bytes(),
            );
            assert_eq!(p[0].status, ClipStatus::Error("EINVAL".into()), "{payload}");
        }
        assert_eq!(unbase64(b"AA=="), Some(vec![0]));
        assert_eq!(unbase64(b"AAE="), Some(vec![0, 1]));
        assert_eq!(unbase64(b""), Some(vec![]));
        for n in 0..50u8 {
            let bytes: Vec<u8> = (0..n).map(|i| i.wrapping_mul(37)).collect();
            assert_eq!(unbase64(base64(&bytes).as_bytes()), Some(bytes));
        }
    }

    #[test]
    fn a_refusal_carries_its_code_and_a_write_reply_is_not_a_read() {
        let p = packets(b"\x1b]5522;type=read:status=EPERM:id=r1\x1b\\");
        assert_eq!(p[0].status, ClipStatus::Error("EPERM".into()));
        assert_eq!(p[0].id.as_deref(), Some("r1"));
        assert!(decode(b"\x1b]5522;type=write:status=DONE\x1b\\").is_empty());
        // A password that is not base64 is not kept, so it cannot be sent back.
        let p = packets(b"\x1b]5522;type=read:status=OK:pw=a\x1b\\");
        assert_eq!(p[0].pw, None);
    }

    #[test]
    fn the_read_carries_the_password_and_the_paste_events_name() {
        let read = ClipRead {
            mime: "image/png".into(),
            pw: Some("c2VjcmV0".into()),
            id: "r1".into(),
            primary: false,
        };
        assert_eq!(
            read.sequence(),
            b"\x1b]5522;type=read:id=r1:pw=c2VjcmV0:name=UGFzdGUgZXZlbnQ=;aW1hZ2UvcG5n\x1b\\"
        );
        let read = ClipRead {
            pw: None,
            primary: true,
            ..read
        };
        assert_eq!(
            read.sequence(),
            b"\x1b]5522;type=read:loc=primary:id=r1;aW1hZ2UvcG5n\x1b\\"
        );
    }

    #[test]
    fn the_mode_follows_the_focus_once_the_terminal_says_it_speaks() {
        let mut m = PasteEvents::new(true, false, true);
        assert_eq!(m.arm(), b"\x1b[?5522$p\x1b[5n");
        assert_eq!(m.mode_report(PASTE_EVENTS, 2), b"\x1b[?5522h");
        m.fence();
        assert_eq!(m.focus(false), b"\x1b[?5522l");
        assert!(m.focus(false).is_empty(), "taken back once");
        assert_eq!(m.focus(true), b"\x1b[?5522h", "and not asked again");
        assert_eq!(disarm(&m.on_flag(), m.route()), b"\x1b[?5522l");
        assert_eq!(m.resumed(), b"\x1b[?5522h");
    }

    #[test]
    fn a_terminal_that_does_not_speak_it_is_never_put_in_the_mode() {
        for setting in [0, 4] {
            let mut m = PasteEvents::new(true, false, true);
            m.arm();
            assert!(m.mode_report(PASTE_EVENTS, setting).is_empty());
            assert!(m.focus(true).is_empty());
        }
        let mut m = PasteEvents::new(true, false, true);
        m.arm();
        m.fence();
        assert!(m.focus(true).is_empty(), "the fence alone is a no");
        assert!(m.mode_report(PASTE_EVENTS, 2).is_empty(), "too late");
        let mut m = PasteEvents::new(false, false, true);
        assert!(m.arm().is_empty() && m.focus(true).is_empty(), "not wanted");
    }

    /// Inside tmux everything is wrapped, and a pane that is not in front asks nothing: the answer
    /// would be typed into the one that is.
    #[test]
    fn in_tmux_it_is_wrapped_and_waits_for_the_focus() {
        let mut m = PasteEvents::new(true, true, false);
        assert!(m.arm().is_empty());
        assert_eq!(
            m.focus(true),
            b"\x1bPtmux;\x1b\x1b[?5522$p\x1b\\\x1bPtmux;\x1b\x1b[5n\x1b\\"
        );
        // The focus left before the answer came: asked again, and not taken for a no.
        assert!(m.focus(false).is_empty());
        assert!(m.focus(true).starts_with(b"\x1bPtmux;\x1b\x1b[?5522$p"));
        assert_eq!(
            m.mode_report(PASTE_EVENTS, 2),
            b"\x1bPtmux;\x1b\x1b[?5522h\x1b\\"
        );
        assert_eq!(m.focus(false), b"\x1bPtmux;\x1b\x1b[?5522l\x1b\\");
    }

    #[test]
    fn a_panes_program_never_reads_the_terminals_answers() {
        let mut raw = b"ls".to_vec();
        raw.extend_from_slice(RECORDED);
        raw.extend_from_slice(b"\x1b[0n\x1b[93;3u5522;type=read:status=OK\x1b\\\x1b[A\r");
        assert_eq!(without_answers(&raw), b"ls\x1b[A\r");
        let pasted = b"\x1b[200~\x1b[0n\x1b[201~";
        assert_eq!(without_answers(pasted), pasted);
        // A dark/light flip in the middle of typing: mode 2031 pushes the report unasked, and the
        // pane is reading the same stream. It is an answer, so it is cut.
        let mut flip = b"a".to_vec();
        flip.extend_from_slice(b"\x1b[?997;2nb");
        assert_eq!(without_answers(&flip), b"ab");
    }
}
