//! Mode 2033 — the terminal says when the program's pixels are on screen.

#[cfg(test)]
mod tests {
    use super::{disable, enable, query, report, MODE};
    use crate::term::{decode, decode_prefix, Event};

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
