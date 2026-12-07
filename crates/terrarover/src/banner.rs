//! Start-up banner of the `terrarover` executable.
//!
//! A small rover with its radar mast and, next to it, the TERRAROVER name
//! written in large block letters in the colours of the logo
//! (`docs/assets/logo/terrarover-banner.svg`: "Terra" green `#5FA872`,
//! "Rover" orange `#F28C28`), then the tagline and a version line
//! `v<version> (<commit>) · <mode>`.
//!
//! Everything here is pure: the caller detects the stream and the
//! environment ([`Environment::detect`]), [`Presentation::select`] decides
//! what to show and [`Banner::render`] builds the text. Writing it is left
//! to `main.rs`, so the rules are unit-tested without a terminal.
//!
//! The banner is cosmetic: it is written once, before any thread starts,
//! with no delay and write errors ignored, so it can never hold up or
//! prevent the start of the rover.

use std::ffi::OsStr;
use std::fmt;
use std::io::IsTerminal;

/// Version of the `terrarover` package (`Cargo.toml` of the workspace).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Short Git commit the binary was built from, when `build.rs` could get it
/// (`git rev-parse --short HEAD`); `None` for a build outside a Git checkout
/// or without `git` (e.g. inside the `cross` container).
pub const COMMIT: Option<&str> = option_env!("TERRAROVER_GIT_COMMIT");

/// Column where the text (wordmark, tagline, version) starts, right of the
/// rover.
const TEXT_COLUMN: usize = 24;

/// What `terrarover run` drives: the real board or the simulated world.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunMode {
    /// Linux hardware adapters (`terrarover run`).
    Hardware,
    /// Simulated adapters (`terrarover run --sim`).
    Simulation,
}

impl RunMode {
    /// Mode of a `run` invocation, from its `--sim` flag.
    #[must_use]
    pub fn from_sim_flag(sim: bool) -> Self {
        if sim {
            Self::Simulation
        } else {
            Self::Hardware
        }
    }
}

impl fmt::Display for RunMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Hardware => "hardware",
            Self::Simulation => "simulation",
        })
    }
}

/// Facts about the output stream and the process environment that decide
/// how the banner is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Environment {
    /// The stream (stderr for `run`, stdout for `--help`) is a terminal.
    pub is_terminal: bool,
    /// `NO_COLOR` is set to a non-empty value.
    pub no_color: bool,
    /// `TERM` is `dumb` (a terminal without escape sequence support).
    pub dumb_terminal: bool,
}

impl Environment {
    /// Reads the environment of the current process for `stream`.
    ///
    /// `stream` is the handle the banner will be written to (e.g.
    /// `std::io::stderr()`); only its [`IsTerminal`] status is used.
    #[must_use]
    pub fn detect(stream: &impl IsTerminal) -> Self {
        Self::from_vars(
            stream.is_terminal(),
            std::env::var_os("NO_COLOR").as_deref(),
            std::env::var_os("TERM").as_deref(),
        )
    }

    /// Builds the environment from explicit values (pure, for the tests).
    ///
    /// `no_color` and `term` are the values of `NO_COLOR` and `TERM`, `None`
    /// when unset.
    #[must_use]
    pub fn from_vars(is_terminal: bool, no_color: Option<&OsStr>, term: Option<&OsStr>) -> Self {
        Self {
            is_terminal,
            // https://no-color.org: "when present and not an empty string".
            no_color: no_color.is_some_and(|value| !value.is_empty()),
            dumb_terminal: term.is_some_and(|value| value == "dumb"),
        }
    }
}

/// How the banner is shown on a given stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presentation {
    /// The ASCII art with the name and the version line (interactive use).
    Art {
        /// Truecolor ANSI escape sequences are used.
        color: bool,
    },
    /// No art: a single plain line (`--help` in a pipe) or a single `tracing`
    /// message (`run` under systemd, where the journal already timestamps
    /// and prefixes every line).
    Line,
}

impl Presentation {
    /// Chooses the presentation for `env`.
    ///
    /// - Not a terminal (systemd journal, pipe, file): [`Presentation::Line`],
    ///   so that logs stay one event per line.
    /// - Terminal: [`Presentation::Art`], in colour unless `NO_COLOR` is set
    ///   or `TERM` is `dumb`.
    #[must_use]
    pub fn select(env: &Environment) -> Self {
        if !env.is_terminal {
            Self::Line
        } else {
            Self::Art {
                color: !env.no_color && !env.dumb_terminal,
            }
        }
    }

    /// `true` when escape sequences may be written: the same rule applies
    /// to the colours of the log lines on stderr.
    #[must_use]
    pub fn is_colored(self) -> bool {
        matches!(self, Self::Art { color: true })
    }
}

/// Identity of the running binary, shown by the banner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Banner<'a> {
    /// Package version, without the leading `v`.
    pub version: &'a str,
    /// Short Git commit, if known.
    pub commit: Option<&'a str>,
    /// Mode of `run`; `None` for `--help`, which runs nothing.
    pub mode: Option<RunMode>,
}

impl Banner<'static> {
    /// Banner of this build ([`VERSION`], [`COMMIT`]) for `mode`.
    #[must_use]
    pub fn current(mode: Option<RunMode>) -> Self {
        Self {
            version: VERSION,
            commit: COMMIT,
            mode,
        }
    }
}

impl Banner<'_> {
    /// `v0.1.0 (520f762) · simulation`; the commit and the mode are left out
    /// when unknown.
    #[must_use]
    pub fn version_line(&self) -> String {
        let mut line = format!("v{}", self.version);
        if let Some(commit) = self.commit {
            line.push_str(&format!(" ({commit})"));
        }
        if let Some(mode) = self.mode {
            line.push_str(&format!(" · {mode}"));
        }
        line
    }

    /// Output of `--version`: `terrarover 0.1.0 (520f762)` (the usual
    /// `<program> <version>` form that scripts expect).
    #[must_use]
    pub fn version_output(&self) -> String {
        match self.commit {
            Some(commit) => format!("terrarover {} ({commit})", self.version),
            None => format!("terrarover {}", self.version),
        }
    }

    /// Single-line form, for [`Presentation::Line`]:
    /// `TerraRover v0.1.0 (520f762) starting (simulation)` when a mode is
    /// set (the `tracing` message of `run`), `TerraRover v0.1.0 (520f762)`
    /// otherwise (header of `--help`).
    #[must_use]
    pub fn one_line(&self) -> String {
        let mut line = format!("TerraRover v{}", self.version);
        if let Some(commit) = self.commit {
            line.push_str(&format!(" ({commit})"));
        }
        if let Some(mode) = self.mode {
            line.push_str(&format!(" starting ({mode})"));
        }
        line
    }

    /// Text of the banner for `presentation`, ending with a newline.
    ///
    /// [`Presentation::Art`] gives at most 10 lines of at most 80 columns
    /// (escape sequences excluded); [`Presentation::Line`] gives
    /// [`Banner::one_line`].
    #[must_use]
    pub fn render(&self, presentation: Presentation) -> String {
        match presentation {
            Presentation::Line => format!("{}\n", self.one_line()),
            Presentation::Art { color } => self.render_art(color),
        }
    }

    /// Rover on the left; on the right, the block-letter wordmark, then
    /// the tagline (next to the wheels) and the version line (below them).
    fn render_art(&self, color: bool) -> String {
        let version_line = self.version_line();
        // Text column, line by line: the five wordmark rows ("Terra" green,
        // "Rover" orange, as in the logo), the tagline, the version.
        let mut text: Vec<Vec<Segment<'_>>> = WORDMARK
            .iter()
            .map(|&(terra, rover)| {
                vec![
                    (Tone::Green, terra),
                    (Tone::Plain, WORDMARK_GAP),
                    (Tone::Orange, rover),
                ]
            })
            .collect();
        text.push(vec![(Tone::Text, TAGLINE)]);
        text.push(vec![(Tone::Text, version_line.as_str())]);

        let rows = ART.len().max(text.len());
        let mut out = String::new();
        for row in 0..rows {
            let art: &[Segment<'_>] = ART.get(row).copied().unwrap_or(&[]);
            let art_width: usize = art.iter().map(|(_, s)| s.chars().count()).sum();
            push_segments(&mut out, art, color);
            if let Some(text) = text.get(row) {
                // Plain spaces: padding needs no colour.
                out.extend(std::iter::repeat_n(
                    ' ',
                    TEXT_COLUMN.saturating_sub(art_width),
                ));
                push_segments(&mut out, text, color);
            }
            out.push('\n');
        }
        out
    }
}

/// English tagline (code strings are in English, `CLAUDE.md`); the logo
/// carries the French one: « Rover d'exploration et de surveillance en Rust ».
const TAGLINE: &str = "Exploration and surveillance rover in Rust";

/// Colour of a piece of the banner, taken from the logo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    /// Default terminal colour (spaces).
    Plain,
    /// `#5FA872`: "Terra", rover body.
    Green,
    /// `#F28C28`: "Rover", radar waves, camera eye, lights.
    Orange,
    /// `#C9D6CC`: tagline and version.
    Text,
}

impl Tone {
    /// Truecolor foreground sequence (`ESC [ 38 ; 2 ; r ; g ; b m`), or
    /// `None` for the default colour.
    fn sgr(self) -> Option<&'static str> {
        match self {
            Self::Plain => None,
            Self::Green => Some("\x1b[38;2;95;168;114m"),
            Self::Orange => Some("\x1b[38;2;242;140;40m"),
            Self::Text => Some("\x1b[38;2;201;214;204m"),
        }
    }
}

/// The TERRAROVER wordmark, 5 rows high: ("TERRA", "ROVER") per row, each
/// letter 4 columns wide and separated by one column. Full blocks (U+2588)
/// draw the strokes; the V narrows with half blocks (U+2590, U+258C) so that
/// it does not read as a U. All of them are one column wide in monospaced
/// terminals, so the width is the character count; they need no colour
/// support to read, and take the logo colours when colour is enabled.
/// "ROVER" rows carry no trailing spaces.
const WORDMARK: [(&str, &str); 5] = [
    ("████ ████ ███  ███   ██ ", "███   ██  █  █ ████ ███"),
    (" ██  █    █  █ █  █ █  █", "█  █ █  █ █  █ █    █  █"),
    (" ██  ███  ███  ███  ████", "███  █  █ ▐▌▐▌ ███  ███"),
    (" ██  █    █ █  █ █  █  █", "█ █  █  █  ██  █    █ █"),
    (" ██  ████ █  █ █  █ █  █", "█  █  ██   ▐▌  ████ █  █"),
];

/// Space between "TERRA" and "ROVER" in the wordmark.
const WORDMARK_GAP: &str = "  ";

/// A run of text in one tone.
type Segment<'a> = (Tone, &'a str);

/// Resets every SGR attribute (here, the colour).
const RESET: &str = "\x1b[0m";

/// The rover, mirroring the logo: radar waves above the mast, the camera
/// eye, the deck, the body with its two lights, the wheels. Every line is
/// centred on column 10.
const ART: [&[Segment<'static>]; 6] = [
    &[(Tone::Plain, "       "), (Tone::Orange, ".-\"\"\"-.")],
    &[(Tone::Plain, "      "), (Tone::Orange, "/ .-\"-. \\")],
    &[(Tone::Plain, "         "), (Tone::Orange, "(o)")],
    &[(Tone::Plain, "    "), (Tone::Green, "______|______")],
    &[
        (Tone::Plain, "   "),
        (Tone::Green, "[|  "),
        (Tone::Orange, "o"),
        (Tone::Green, "     "),
        (Tone::Orange, "o"),
        (Tone::Green, "  |]"),
    ],
    &[(Tone::Plain, "   "), (Tone::Green, "(O)---------(O)")],
];

/// Appends `segments`, each wrapped in its colour when `color` is set; the
/// colour is reset after every coloured run so that nothing leaks into the
/// following log lines.
fn push_segments(out: &mut String, segments: &[Segment<'_>], color: bool) {
    for &(tone, text) in segments {
        match tone.sgr().filter(|_| color) {
            Some(sgr) => {
                out.push_str(sgr);
                out.push_str(text);
                out.push_str(RESET);
            }
            None => out.push_str(text),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Removes the `ESC [ … m` sequences, to measure the visible width.
    fn strip_ansi(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                // Skip up to and including the final `m`.
                chars.by_ref().find(|&c| c == 'm');
            } else {
                out.push(c);
            }
        }
        out
    }

    fn terminal() -> Environment {
        Environment::from_vars(true, None, Some(OsStr::new("xterm-256color")))
    }

    /// Worst realistic case: pre-release version, long abbreviated hash.
    fn long_banner() -> Banner<'static> {
        Banner {
            version: "10.20.30-alpha.1",
            commit: Some("0123456789abcdef"),
            mode: Some(RunMode::Simulation),
        }
    }

    #[test]
    fn terminal_gets_coloured_art() {
        assert_eq!(
            Presentation::select(&terminal()),
            Presentation::Art { color: true }
        );
        let unset_term = Environment::from_vars(true, None, None);
        assert_eq!(
            Presentation::select(&unset_term),
            Presentation::Art { color: true }
        );
    }

    #[test]
    fn no_color_disables_colour_only_when_not_empty() {
        let set = Environment::from_vars(true, Some(OsStr::new("1")), None);
        assert_eq!(
            Presentation::select(&set),
            Presentation::Art { color: false }
        );
        let empty = Environment::from_vars(true, Some(OsStr::new("")), None);
        assert_eq!(
            Presentation::select(&empty),
            Presentation::Art { color: true }
        );
    }

    #[test]
    fn only_coloured_art_allows_escape_sequences() {
        assert!(Presentation::Art { color: true }.is_colored());
        assert!(!Presentation::Art { color: false }.is_colored());
        assert!(!Presentation::Line.is_colored());
    }

    #[test]
    fn dumb_terminal_gets_plain_art() {
        let env = Environment::from_vars(true, None, Some(OsStr::new("dumb")));
        assert_eq!(
            Presentation::select(&env),
            Presentation::Art { color: false }
        );
    }

    #[test]
    fn non_terminal_gets_a_single_line() {
        for env in [
            Environment::from_vars(false, None, Some(OsStr::new("xterm"))),
            Environment::from_vars(false, Some(OsStr::new("1")), Some(OsStr::new("dumb"))),
        ] {
            assert_eq!(Presentation::select(&env), Presentation::Line);
        }
        let banner = Banner::current(Some(RunMode::Hardware));
        let text = banner.render(Presentation::Line);
        assert_eq!(text.lines().count(), 1);
        assert!(!text.contains('\x1b'));
    }

    #[test]
    fn art_fits_in_80_columns_and_10_lines() {
        for color in [false, true] {
            let text = long_banner().render(Presentation::Art { color });
            assert!(text.lines().count() <= 10, "{text}");
            for line in text.lines() {
                let width = strip_ansi(line).chars().count();
                assert!(width <= 80, "{width} columns: {line:?}");
                assert_eq!(line, line.trim_end(), "trailing spaces: {line:?}");
            }
        }
    }

    #[test]
    fn colour_changes_nothing_but_escape_sequences() {
        let plain = long_banner().render(Presentation::Art { color: false });
        let coloured = long_banner().render(Presentation::Art { color: true });
        assert!(!plain.contains('\x1b'));
        assert!(coloured.contains("\x1b[38;2;95;168;114m")); // #5FA872
        assert!(coloured.contains("\x1b[38;2;242;140;40m")); // #F28C28
        assert_eq!(strip_ansi(&coloured), plain);
    }

    #[test]
    fn wordmark_letters_are_four_columns_wide() {
        // 5 letters of 4 columns + 4 separators = 24 columns per word;
        // "ROVER" rows may be shorter only by their trimmed trailing spaces.
        for (terra, rover) in WORDMARK {
            assert_eq!(terra.chars().count(), 24, "{terra:?}");
            assert!(rover.chars().count() <= 24, "{rover:?}");
            assert_eq!(rover, rover.trim_end(), "{rover:?}");
        }
    }

    #[test]
    fn art_shows_name_and_version_line() {
        let banner = Banner {
            version: "0.1.0",
            commit: Some("520f762"),
            mode: Some(RunMode::Simulation),
        };
        let text = banner.render(Presentation::Art { color: false });
        for (terra, rover) in WORDMARK {
            assert!(
                text.contains(&format!("{terra}{WORDMARK_GAP}{rover}")),
                "{text}"
            );
        }
        assert!(text.contains(TAGLINE), "{text}");
        assert!(text.contains("v0.1.0 (520f762) · simulation"), "{text}");
    }

    #[test]
    fn version_line_omits_what_is_unknown() {
        let mut banner = Banner {
            version: "0.1.0",
            commit: None,
            mode: Some(RunMode::Hardware),
        };
        assert_eq!(banner.version_line(), "v0.1.0 · hardware");
        assert_eq!(banner.one_line(), "TerraRover v0.1.0 starting (hardware)");
        assert_eq!(banner.version_output(), "terrarover 0.1.0");
        banner.mode = None;
        banner.commit = Some("abc1234");
        assert_eq!(banner.version_line(), "v0.1.0 (abc1234)");
        assert_eq!(banner.one_line(), "TerraRover v0.1.0 (abc1234)");
        assert_eq!(banner.version_output(), "terrarover 0.1.0 (abc1234)");
    }

    #[test]
    fn current_banner_uses_the_package_version() {
        let banner = Banner::current(Some(RunMode::from_sim_flag(true)));
        assert_eq!(banner.version, env!("CARGO_PKG_VERSION"));
        assert!(banner.one_line().contains(&format!("v{VERSION}")));
        assert!(banner.one_line().ends_with("starting (simulation)"));
        assert_eq!(RunMode::from_sim_flag(false), RunMode::Hardware);
    }
}
