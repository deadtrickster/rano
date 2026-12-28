//! Mode 2033 — the terminal says when the program's pixels are on screen.
//!
//! Focus (`?1004`) says which window holds the keyboard. Mode 2033 says something no focus
//! report can: whether the surface is drawn at all. Ghostty's word is the surface's occlusion
//! — a window that is minimised, fully covered, or switched away to another tab reports `not
//! visible` while still holding the focus (`src/Surface.zig`, `occlusionCallback`). A host
//! that decides who is waiting on it needs the two facts apart.
//!
//! The wire, read from the source of the two terminals that implement it — Ghostty
//! (`src/terminal/modes.zig` names the mode `report_visibility`, `device_status.zig` writes
//! the report, `stream_terminal.zig` tests that enabling answers at once) and kitty
//! (`kitty/modes.h` `VISIBILITY_REPORTS`, `kitty/screen.c` `screen_visibility_changed`) — and
//! from a byte recording through tmux 3.6 (see `tests/visibility_2033.rs`):
//!
//! - `CSI ? 2033 h` turns reports on. **Both terminals answer the enable immediately with the
//!   state they are in**, so enabling is also the probe: an answer means the terminal speaks
//!   the mode, and a silence means the host keeps the rule it had.
//! - `CSI ? 2033 l` turns them off, and neither sends anything for it.
//! - `CSI ? 998 n` asks the current state once, without touching the mode.
//! - `CSI ? 2033 $ p` (DECRQM) is answered `CSI ? 2033 ; 1 $ y` when set and `; 2 $ y` when
//!   known and unset; rano already decodes that as [`crate::term::Event::ModeReport`].
//! - the report itself is `CSI ? 999 ; 1 n` (potentially visible) or `CSI ? 999 ; 2 n`
//!   (not visible).
//!
//! tmux 3.6 knows nothing of 2033: a pane's plain `CSI ? 2033 h` never reaches the terminal on
//! the other side of it, and tmux answers neither `CSI ? 998 n` nor DECRQM with anything at
//! all. The DCS passthrough carries the enable ([`enable`] wraps itself when there is a tmux
//! in between), and the report — asked for by that pane or by nothing — comes back to **the
//! pane that is in front**. So behind tmux the fact is the surface's, delivered to whoever can
//! see it: a pane that is not active is told nothing, and only `focus-events` says anything to
//! it about the focus.

use crate::term::proto;

/// The mode's number, as both terminals name it.
pub const MODE: u16 = 2033;

/// Reports on. A terminal that speaks the mode answers at once, which is what makes this the
/// probe as well as the switch.
pub fn enable(in_tmux: bool) -> Vec<u8> {
    send(b"\x1b[?2033h", in_tmux)
}

/// Reports off. Written on the way out: a mode left switched on speaks to whatever runs next
/// in this terminal, or in this tmux pane.
pub fn disable(in_tmux: bool) -> Vec<u8> {
    send(b"\x1b[?2033l", in_tmux)
}

/// The current state, once, leaving the mode as it was. Useful after a resume, when the
/// program missed whatever the surface did while it was stopped.
pub fn query(in_tmux: bool) -> Vec<u8> {
    send(b"\x1b[?998n", in_tmux)
}

/// `seq` as this terminal must receive it: plainly to a terminal that speaks the mode, inside
/// the DCS passthrough to a tmux that forwards one.
fn send(seq: &[u8], in_tmux: bool) -> Vec<u8> {
    if in_tmux {
        proto::through_tmux(seq)
    } else {
        seq.to_vec()
    }
}

/// What a `CSI ? … n` says about visibility: `Some(true)` for `999;1`, `Some(false)` for
/// `999;2`, and `None` for every other device status report. `params` is the CSI's parameter
/// bytes with the `?` already taken off.
pub fn report(params: &[u8]) -> Option<bool> {
    match params {
        b"999;1" => Some(true),
        b"999;2" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{MODE, disable, enable, query, report};
    use crate::term::{Event, decode, decode_prefix};

    /// `?999;1` is potentially visible and `?999;2` is not, exactly as Ghostty
    /// (`src/terminal/device_status.zig`, `encodeVisibilityReport`) and kitty
    /// (`kitty/screen.c`, `send_visibility_report`) write them.
    #[test]
    fn a_report_says_visible_or_not() {
        assert_eq!(report(b"999;1"), Some(true));
        assert_eq!(report(b"999;2"), Some(false));
    }

    /// Every other device status report is nobody's visibility.
    #[test]
    fn nothing_else_is_a_visibility_report() {
        for params in [
            b"999;0".as_slice(),
            b"999;3".as_slice(),
            b"999".as_slice(),
            b"997;1".as_slice(),
            b"5".as_slice(),
            b"6".as_slice(),
            b"9999;1".as_slice(),
        ] {
            assert_eq!(report(params), None, "{params:?} is not one");
        }
    }

    /// The enable is what a terminal that speaks the mode answers at once — Ghostty
    /// (`stream_terminal.zig`: "Enabling always sends an immediate report, even when already
    /// enabled") and kitty (`screen.c`: `case VISIBILITY_REPORTS: ... if (val)
    /// send_visibility_report`) both do — so it doubles as the probe.
    #[test]
    fn the_enable_is_plain_to_a_terminal_and_wrapped_for_a_tmux_client() {
        assert_eq!(enable(false), b"\x1b[?2033h");
        assert_eq!(disable(false), b"\x1b[?2033l");
        assert_eq!(query(false), b"\x1b[?998n");
        // Behind tmux the sequence has to travel inside the DCS passthrough, with its own ESC
        // doubled so it cannot end the wrapper early.
        assert_eq!(enable(true), b"\x1bPtmux;\x1b\x1b[?2033h\x1b\\");
        assert_eq!(disable(true), b"\x1bPtmux;\x1b\x1b[?2033l\x1b\\");
        assert_eq!(query(true), b"\x1bPtmux;\x1b\x1b[?998n\x1b\\");
        assert_eq!(MODE, 2033);
    }

    /// A report is one event and no typed punctuation.
    #[test]
    fn a_report_decodes_to_one_event_and_nothing_typed() {
        assert_eq!(
            decode(b"\x1b[?999;2n"),
            vec![Event::Visibility { visible: false }]
        );
        assert_eq!(
            decode(b"\x1b[?999;1n"),
            vec![Event::Visibility { visible: true }]
        );
    }

    /// Half a report is held, not typed: the digits are nobody's text at a prompt.
    #[test]
    fn a_report_cut_after_its_params_is_held_not_typed() {
        let (events, used) = decode_prefix(b"\x1b[?999;", false);
        assert!(events.is_empty(), "{events:?}");
        assert_eq!(used, 0, "the tail is carried into the next read");
    }

    /// The stream tmux 3.6 put on a pane's input in one read, recorded byte for byte by a
    /// harness whose pty was the outer terminal (`hidden` then `potentially_visible`, with no
    /// request from the pane). Both reports arrive, and nothing else is in it.
    #[test]
    fn the_recorded_tmux_stream_is_two_reports_and_nothing_else() {
        let recorded = b"\x1b[?999;2n\x1b[?999;1n";
        assert_eq!(
            decode(recorded),
            vec![
                Event::Visibility { visible: false },
                Event::Visibility { visible: true },
            ]
        );
    }
}
