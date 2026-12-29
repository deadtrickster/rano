//! What the terminal on the other end can do beyond drawing cells: eleven switches decided once
//! here, each on only for a terminal known to speak it, since one that does not may print the
//! sequence as garbage. `RANO_TERM_FEATURES` overrides either way; inside tmux only what tmux
//! forwards itself is on — the clipboard, and the theme report from tmux 3.6 — plus the
//! notification, which travels inside the multiplexer's wrapper and is therefore on whenever a
//! DCS gets through.

/// The eleven, as switches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Features {
    /// Desktop notifications (OSC 9) and focus reporting (`?1004`), which says when to send one.
    pub notify: bool,
    /// The tab/titlebar progress bar (OSC 9;4).
    pub progress: bool,
    /// The kitty keyboard protocol (`CSI > 1 u`): Shift+Enter, an Esc never half an arrow key.
    pub keys: bool,
    /// Hyperlinks (OSC 8).
    pub links: bool,
    /// Writing the system clipboard (OSC 52).
    pub clipboard: bool,
    /// Inline images; which protocol carries them is [`Features::proto`].
    pub images: bool,
    /// Asking the terminal its background colour (OSC 11) to choose a light or dark palette, and
    /// following a flip while we run: mode 2031 makes the terminal push `CSI ?997;1n` / `;2n`.
    pub background: bool,
    /// Paste events and clipboard reads (`?5522`, OSC 5522), for a host that asks for them
    /// ([`crate::term::Options::paste_events`]). The terminal is still asked before the mode is on.
    pub paste: bool,
    /// Visibility reports (`?2033`): the terminal says when its pixels are on screen, which is
    /// not what the focus says. See [`super::visibility`].
    pub visibility: bool,
    /// OSC 99: the notification's id, its buttons, and the click reported back to the program.
    /// On only for the terminal known to *act* on it: one that parses 99 and shows nothing loses
    /// the notification entirely, which is worse than the OSC 9 it would otherwise have had.
    pub notify99: bool,
    /// OSC 777 rather than OSC 9: a title and a body, urxvt and the family that copied it.
    pub notify777: bool,
    /// How a picture is delivered when [`Features::images`] is on — a field, not a second
    /// detection, so the two cannot disagree.
    pub proto: crate::term::Proto,
    /// tmux said `allow-passthrough` is off: the reason a picture cannot be drawn, and what M-p
    /// must tell the operator to change.
    pub tmux_passthrough_off: bool,
    /// tmux said `focus-events` is off: the one reason paste events are not used in a tmux that
    /// could carry them, and what to tell the operator to change. A pane never told it lost the
    /// focus would leave the mode on for every other pane.
    pub tmux_focus_off: bool,
    /// There is a tmux in between, so what it does not know goes out wrapped.
    pub tmux: bool,
    /// tmux said this pane was not in front when the program started.
    pub pane_hidden: bool,
}

const NAMES: [&str; 11] = [
    "notify",
    "progress",
    "keys",
    "links",
    "clipboard",
    "images",
    "background",
    "paste",
    "visibility",
    "notify99",
    "notify777",
];

impl Features {
    pub const ALL: Features = Features {
        notify: true,
        progress: true,
        keys: true,
        links: true,
        clipboard: true,
        images: true,
        background: true,
        paste: true,
        visibility: true,
        notify99: true,
        notify777: true,
        proto: crate::term::Proto::Kitty,
        tmux_passthrough_off: false,
        tmux_focus_off: false,
        tmux: false,
        pane_hidden: false,
    };

    /// What Ghostty gets: everything but the progress bar, which it animates for a whole turn,
    /// and but the two spellings it does not act on. OSC 99 it parses and does nothing with, so
    /// the notification would simply never appear, where OSC 9 does; OSC 777 is urxvt's.
    pub const GHOSTTY: Features = Features {
        progress: false,
        notify99: false,
        notify777: false,
        ..Features::ALL
    };

    /// From this process's environment, asking tmux only where it can change the answer.
    pub fn detect() -> Features {
        let mut env = crate::term::proto::Env::now();
        let wanted = words();
        let mut f = Features::of_env(&env, &wanted);
        if env.tmux {
            // What only tmux knows, asked once: the client's real name, whether DCS is forwarded
            // and where the focus is.
            env.ask_tmux();
            f.paste_in_tmux(&env, &wanted);
            f.visibility_in_tmux(&env, &wanted);
            f.notify_in_tmux(&env, &wanted);
        }
        if !f.images {
            // A name promises nothing over ssh; the terminal's own answer does.
            f.proto = crate::term::Proto::detect(&env, true);
            f.images = f.proto.speaks();
        }
        f.tmux_passthrough_off = env.tmux && env.passthrough == Some(false);
        f
    }

    /// Paste events behind a tmux that was asked: with a client that speaks them, the passthrough
    /// that carries them and the focus reports that say when to take the mode back.
    fn paste_in_tmux(&mut self, env: &crate::term::proto::Env, wanted: &str) {
        self.tmux = true;
        self.pane_hidden = env.pane_hidden;
        let declined = wanted
            .split(',')
            .any(|w| matches!(w.trim(), "-paste" | "none"));
        let carried = crate::term::proto::paste_family(env) && env.passthrough == Some(true);
        if self.paste || declined || !carried {
            return;
        }
        self.paste = env.focus_events == Some(true);
        self.tmux_focus_off = env.focus_events == Some(false);
    }

    /// Visibility reports behind a tmux: the client's terminal speaks the mode, and the DCS
    /// passthrough can carry the enable. tmux itself never answers for 2033 — measured on 3.6, a
    /// plain `CSI ? 2033 h` from a pane reaches nothing, and tmux replies to neither `CSI ? 998 n`
    /// nor DECRQM with a byte — so without the passthrough there is nothing to switch on and no
    /// report to read, and the host keeps whatever rule it had.
    fn visibility_in_tmux(&mut self, env: &crate::term::proto::Env, wanted: &str) {
        let declined = wanted
            .split(',')
            .any(|w| matches!(w.trim(), "-visibility" | "none"));
        if self.visibility || declined {
            return;
        }
        self.visibility =
            crate::term::proto::visibility_family(env) && env.passthrough == Some(true);
    }

    /// The notification behind a tmux. A bare OSC never reaches the terminal — the multiplexer
    /// eats it — while a wrapped one either arrives or is dropped by the same option that
    /// dropped the picture, so a notification is worth wrapping whenever tmux was not heard to
    /// refuse it.
    fn notify_in_tmux(&mut self, env: &crate::term::proto::Env, wanted: &str) {
        self.tmux = true;
        // An override that named the notification decided it already, either way.
        if wanted
            .split(',')
            .map(str::trim)
            .any(|w| w == "none" || w.trim_start_matches(['+', '-']).starts_with("notify"))
        {
            return;
        }
        self.notify = env.passthrough != Some(false);
        self.notify99 =
            self.notify && env.passthrough == Some(true) && crate::term::notify::acts_on_99(env);
    }

    /// The decision from its four inputs, so it can be tested without the environment.
    pub fn from_env(term: &str, term_program: &str, in_tmux: bool, wanted: &str) -> Features {
        let env = crate::term::proto::Env {
            term: term.to_string(),
            term_program: term_program.to_string(),
            tmux: in_tmux || term.starts_with("screen") || term.starts_with("tmux"),
            ..crate::term::proto::Env::default()
        };
        Features::of_env(&env, wanted)
    }

    /// The decision, from the environment as facts.
    fn of_env(env: &crate::term::proto::Env, wanted: &str) -> Features {
        let ghostty =
            env.term == "xterm-ghostty" || env.term_program.eq_ignore_ascii_case("ghostty");
        let mut f = if ghostty && !env.tmux {
            Features::GHOSTTY
        } else if env.tmux {
            // OSC 52 is the one sequence tmux passes along, so `copy` must not decline it. The
            // theme is on because tmux 3.6 answers a pane's `OSC 11;?` with the OUTER terminal's
            // background and forwards its `?997` report to the panes that set 2031 (measured on
            // 3.6). An older tmux ignores both, which reads as "not told yet", never as garbage.
            Features {
                clipboard: true,
                background: true,
                ..Features::default()
            }
        } else {
            Features::default()
        };
        f.images = f.images || crate::term::proto::Proto::of(env, true).speaks();
        f.paste = !env.tmux && crate::term::proto::paste_family(env);
        f.visibility = !env.tmux && crate::term::proto::visibility_family(env);
        // The notification's spelling, from the names the terminal goes by. A terminal that is
        // not in either family still gets OSC 9 wherever `notify` is on.
        if !env.tmux {
            f.notify99 = crate::term::notify::acts_on_99(env);
            f.notify777 = !f.notify99 && crate::term::notify::acts_on_777(env);
            f.notify = f.notify99 || f.notify777 || f.notify;
        }
        let words: Vec<&str> = wanted
            .split(',')
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .collect();
        for word in &words {
            match *word {
                "all" => f = Features::ALL,
                "none" => f = Features::default(),
                w => {
                    let (on, name) = match w.strip_prefix('-') {
                        Some(n) => (false, n),
                        None => (true, w.strip_prefix('+').unwrap_or(w)),
                    };
                    if let Some(slot) = f.slot(name) {
                        *slot = on;
                    }
                }
            }
        }
        // A spelling on IS a notification: `+notify99` alone must not leave `notify` off, where
        // [`Features::notify_via`] answers `None` and no byte goes out. `-notify` is the switch
        // that turns the whole thing off, spellings with it, and it wins over a spelling.
        if words.contains(&"-notify") {
            f.notify99 = false;
            f.notify777 = false;
        } else if f.notify99 || f.notify777 {
            f.notify = true;
        }
        // Protocol last, after the override: naming `images` where nothing was detected asserts
        // kitty, the one placeholder protocol.
        f.proto = if !f.images {
            crate::term::Proto::None
        } else if crate::term::proto::Proto::of(env, true).speaks() {
            crate::term::proto::Proto::of(env, true)
        } else if names_images(&words) {
            if env.tmux {
                crate::term::Proto::KittyPassthrough
            } else {
                crate::term::Proto::Kitty
            }
        } else {
            crate::term::Proto::None
        };
        f
    }

    fn slot(&mut self, name: &str) -> Option<&mut bool> {
        Some(match name {
            "notify" => &mut self.notify,
            "progress" => &mut self.progress,
            "keys" => &mut self.keys,
            "links" => &mut self.links,
            "clipboard" => &mut self.clipboard,
            "images" => &mut self.images,
            "background" => &mut self.background,
            "paste" => &mut self.paste,
            "visibility" => &mut self.visibility,
            "notify99" => &mut self.notify99,
            "notify777" => &mut self.notify777,
            _ => return None,
        })
    }

    /// The names that are on, for `/status` and the start-up line.
    pub fn names(&self) -> Vec<&'static str> {
        let mut me = *self;
        NAMES
            .iter()
            .copied()
            .filter(|n| me.slot(n).is_some_and(|s| *s))
            .collect()
    }
}

/// Did the override name pictures — `images`, `+images` or `all`, not `-images`/`none`.
fn names_images(words: &[&str]) -> bool {
    words
        .iter()
        .any(|w| *w == "all" || *w == "images" || *w == "+images")
}

/// The rano name when set (even empty — a deliberate no-override), the old name otherwise.
pub fn override_words(rano: Option<String>, letibot: Option<String>) -> String {
    rano.or(letibot).unwrap_or_default()
}

fn words() -> String {
    override_words(
        std::env::var("RANO_TERM_FEATURES").ok(),
        std::env::var("LETIBOT_TERM_FEATURES").ok(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::Proto;

    #[test]
    fn ghostty_gets_all_but_the_progress_bar_and_nothing_else_gets_any_by_default() {
        let f = Features::from_env("xterm-ghostty", "", false, "");
        assert_eq!(f, Features::GHOSTTY);
        assert!(!f.progress, "the progress bar is off by default");
        assert_eq!(
            f.names(),
            vec![
                "notify",
                "keys",
                "links",
                "clipboard",
                "images",
                "background",
                "paste",
                "visibility"
            ],
            "Ghostty is told about OSC 9, the one it shows; 99 parses and shows nothing"
        );
        assert_eq!(
            Features::from_env("xterm-256color", "ghostty", false, ""),
            Features::GHOSTTY
        );
        assert_eq!(
            Features::from_env("xterm-ghostty", "", false, "+progress"),
            // Ghostty with the progress bar on is a full-featured Ghostty except for the two
            // spellings it does not act on.
            Features {
                notify99: false,
                notify777: false,
                ..Features::ALL
            }
        );
        assert_eq!(
            Features::from_env("xterm-ghostty", "", false, "progress"),
            Features {
                notify99: false,
                notify777: false,
                ..Features::ALL
            }
        );
        assert_eq!(
            Features::from_env("xterm-ghostty", "", false, "all"),
            Features::ALL
        );
        for (term, prog) in [
            ("xterm-256color", "Apple_Terminal"),
            ("xterm-256color", ""),
            ("dumb", ""),
        ] {
            assert_eq!(
                Features::from_env(term, prog, false, ""),
                Features::default(),
                "{term} {prog}"
            );
        }
        assert_eq!(
            Features::from_env("xterm-kitty", "", false, "").names(),
            // In the order `NAMES` declares the switches, which is what `names` walks.
            vec!["notify", "images", "paste", "visibility", "notify99"],
            "kitty is the one terminal that acts on a notification with buttons"
        );
        assert_eq!(
            Features::from_env("rxvt-unicode-256color", "", false, "").names(),
            vec!["notify", "notify777"],
            "urxvt spells a notification OSC 777"
        );
        for (term, prog) in [
            ("xterm-256color", "WezTerm"),
            ("xterm-256color", "iTerm.app"),
        ] {
            assert_eq!(
                Features::from_env(term, prog, false, "").names(),
                vec!["images"],
                "{term} {prog}"
            );
        }
        assert_eq!(
            Features::from_env("xterm-kitty", "", false, "-images,-paste").names(),
            vec!["notify", "visibility", "notify99"],
            "the visibility switch is its own, not a second name for the paste one"
        );
        assert_eq!(
            Features::from_env("xterm-kitty", "", false, "-images,-paste,-visibility").names(),
            vec!["notify", "notify99"]
        );
        assert_eq!(
            Features::from_env("xterm-kitty", "", false, "-images,-paste,-notify99").names(),
            vec!["notify", "visibility"],
            "99 turned off is still a notification, spelled OSC 9"
        );
        let tmux = Features::from_env("xterm-ghostty", "ghostty", true, "");
        assert_eq!(tmux.names(), vec!["clipboard", "background"]);
        assert_eq!(
            tmux,
            Features {
                clipboard: true,
                background: true,
                ..Features::default()
            }
        );
        assert_eq!(
            Features::from_env("screen-256color", "", false, "").names(),
            vec!["clipboard", "background"]
        );
        assert_eq!(
            Features::from_env("tmux-256color", "", true, "").names(),
            vec!["clipboard", "background"]
        );
        // …and the operator can still take it back where a tmux is older than 3.6.
        assert_eq!(
            Features::from_env("tmux-256color", "", true, "-background").names(),
            vec!["clipboard"]
        );
    }

    #[test]
    fn pictures_and_their_protocol_agree() {
        assert_eq!(
            Features::from_env("xterm-ghostty", "", false, "").proto,
            Proto::Kitty
        );
        assert_eq!(
            Features::from_env("xterm-256color", "iTerm.app", false, "").proto,
            Proto::Iterm
        );
        assert_eq!(
            Features::from_env("xterm-256color", "Apple_Terminal", false, "").proto,
            Proto::None
        );
        // Insisting `all` where nothing was detected asserts kitty.
        let all = Features::from_env("xterm-256color", "", false, "all");
        assert!(all.images);
        assert_eq!(all.proto, Proto::Kitty);
        assert_eq!(
            Features::from_env("xterm-256color", "", false, "images").proto,
            Proto::Kitty
        );
        assert_eq!(
            Features::from_env("xterm-256color", "", true, "images").proto,
            Proto::KittyPassthrough
        );
        assert_eq!(
            Features::from_env("xterm-kitty", "", false, "-images").proto,
            Proto::None
        );
        assert_eq!(
            Features::from_env("xterm-ghostty", "", false, "none").proto,
            Proto::None
        );
        let tmux = Features::from_env("xterm-ghostty", "ghostty", true, "");
        assert!(!tmux.images);
        assert_eq!(tmux.proto, Proto::None);
    }

    #[test]
    fn the_override_adds_removes_and_replaces() {
        let f = Features::from_env("xterm-ghostty", "", false, "-keys");
        assert!(!f.keys && f.notify && f.images);
        let f = Features::from_env("xterm-256color", "", false, "links,clipboard");
        assert_eq!(f.names(), vec!["links", "clipboard"]);
        assert_eq!(
            Features::from_env("xterm-ghostty", "", false, "none"),
            Features::default()
        );
        // `all` under tmux is delivered as the wrapped form.
        assert_eq!(
            Features::from_env("xterm-256color", "", true, "all"),
            Features {
                proto: Proto::KittyPassthrough,
                ..Features::ALL
            }
        );
        assert_eq!(
            Features::from_env("xterm-256color", "", false, "all"),
            Features::ALL
        );
        assert_eq!(override_words(None, Some("all".into())), "all");
        assert_eq!(
            override_words(Some("none".into()), Some("all".into())),
            "none"
        );
        assert_eq!(override_words(Some(String::new()), Some("all".into())), "");
        assert_eq!(override_words(None, None), "");
        // An unknown word is ignored rather than refusing to start a head.
        assert_eq!(
            Features::from_env("xterm-256color", "", false, "sparkles"),
            Features::default()
        );
    }

    /// Behind tmux the mode needs three things at once, and the one the operator can flip in their
    /// config is named rather than worked around.
    #[test]
    fn tmux_carries_paste_events_only_with_passthrough_and_focus_reports() {
        use crate::term::proto::Env;
        let asked = |client: &str, pass, focus, wanted: &str| {
            let env = Env {
                term: "tmux-256color".into(),
                tmux: true,
                client_type: client.into(),
                passthrough: pass,
                focus_events: focus,
                ..Env::default()
            };
            let mut f = Features::of_env(&env, wanted);
            f.paste_in_tmux(&env, wanted);
            (f.paste, f.tmux_focus_off)
        };
        let (on, off) = (Some(true), Some(false));
        assert_eq!(asked("ghostty 1.4.0", on, on, ""), (true, false));
        assert_eq!(asked("ghostty 1.4.0", on, off, ""), (false, true));
        assert_eq!(asked("ghostty 1.4.0", off, on, ""), (false, false));
        assert_eq!(asked("ghostty 1.4.0", None, None, ""), (false, false));
        assert_eq!(asked("iTerm2 3.6", on, on, ""), (false, false));
        assert_eq!(asked("ghostty 1.4.0", on, on, "-paste"), (false, false));
        assert_eq!(asked("ghostty 1.4.0", on, off, "+paste"), (true, false));
    }

    /// Visibility reports need the client to speak the mode and the passthrough to carry the
    /// enable — nothing else. tmux answers for 2033 itself not at all, so `focus-events` is not
    /// one of the conditions here the way it is for paste events: there is no mode to take back
    /// on a focus report, only one to switch off on the way out.
    #[test]
    fn tmux_carries_visibility_reports_with_the_passthrough_alone() {
        use crate::term::proto::Env;
        let asked = |client: &str, pass, focus, wanted: &str| {
            let env = Env {
                term: "tmux-256color".into(),
                tmux: true,
                client_term: client.into(),
                client_type: client.into(),
                passthrough: pass,
                focus_events: focus,
                ..Env::default()
            };
            let mut f = Features::of_env(&env, wanted);
            f.visibility_in_tmux(&env, wanted);
            f.visibility
        };
        let (on, off) = (Some(true), Some(false));
        assert!(asked("xterm-ghostty", on, on, ""));
        assert!(asked("xterm-kitty", on, off, ""));
        assert!(
            !asked("xterm-ghostty", off, on, ""),
            "no passthrough, no way in"
        );
        assert!(!asked("xterm-ghostty", None, None, ""), "never asked");
        assert!(
            !asked("iTerm2 3.6", on, on, ""),
            "it does not speak the mode"
        );
        assert!(!asked("xterm-ghostty", on, on, "-visibility"));
        assert!(
            asked("iTerm2 3.6", on, on, "+visibility"),
            "the operator's word"
        );
    }

    /// Behind tmux the notification is the one thing worth wrapping: a bare OSC is swallowed
    /// either way, so a wrapper can only help. 99 needs more than that — the client has to be
    /// kitty, and the DCS has to be forwarded.
    #[test]
    fn tmux_carries_the_notification_wrapped_and_99_only_with_a_kitty_client() {
        use crate::term::proto::Env;
        let asked = |client: &str, pass, wanted: &str| {
            let env = Env {
                term: "tmux-256color".into(),
                tmux: true,
                client_term: client.into(),
                client_type: client.into(),
                passthrough: pass,
                ..Env::default()
            };
            let mut f = Features::of_env(&env, wanted);
            f.notify_in_tmux(&env, wanted);
            (f.notify, f.notify99)
        };
        let (on, off) = (Some(true), Some(false));
        assert_eq!(asked("xterm-ghostty", on, ""), (true, false));
        assert_eq!(asked("xterm-kitty", on, ""), (true, true));
        assert_eq!(
            asked("xterm-kitty", off, ""),
            (false, false),
            "a wrapper tmux will not carry is a notification that never arrives"
        );
        assert_eq!(asked("xterm-256color", None, ""), (true, false));
        // An override that named the notification decided it, either way.
        assert_eq!(asked("xterm-kitty", on, "-notify"), (false, false));
        assert_eq!(asked("xterm-ghostty", on, "+notify99"), (true, true));
        assert_eq!(asked("xterm-kitty", on, "none"), (false, false));
    }

    /// The spelling and `notify` are one decision, whichever way the override comes at them:
    /// `+notify99` alone has to put bytes on the wire, `-notify` alone has to put none.
    #[test]
    fn an_override_cannot_leave_a_spelling_with_no_notification_to_spell() {
        use crate::term::NotifyVia;
        let via =
            |term: &str, wanted: &str| Features::from_env(term, "", false, wanted).notify_via();
        assert_eq!(
            via("xterm-ghostty", "+notify99"),
            NotifyVia::Osc99,
            "the override that turns 99 on turns the notification on with it"
        );
        assert_eq!(
            via("rxvt-unicode-256color", "+notify99"),
            NotifyVia::Osc99,
            "an override outranks the name that says 777"
        );
        assert_eq!(via("xterm-kitty", "-notify"), NotifyVia::None);
        assert_eq!(
            via("xterm-kitty", "-notify99"),
            NotifyVia::Osc9,
            "99 off is still a notification, spelled OSC 9"
        );
        assert_eq!(
            via("xterm-ghostty", "-notify777"),
            NotifyVia::Osc9,
            "the same on the other spelling"
        );
    }
}
