//! The emulated screen of one terminal. The rest of the crate does not know the emulator.

use libghostty_vt::{
    Terminal,
    color::Rgb,
    effect::{
        OnProgramStatus, OnPtyWrite, OnSize, ProgramStatus as Report, ProgramStatusKind, ProgramStatusState,
    },
    error::{Error, Result},
    fmt::{Extras, Format, Formatter},
    mode::Mode,
    point::{Coordinate, Point},
    render::RenderState,
    report::SizeReportSize,
    screen,
    selection::Selection,
    snapshot::Decoder,
    terminal::CursorStyle,
};
use std::io;
use sw8_protocol::{ProgramStatus, Size, frame::MAX_PAYLOAD};

/// The history of each terminal stays in memory. The default is 10,000 bytes. This keeps about
/// 5,400 lines of 200 columns.
const SCROLLBACK_BYTES: usize = 10_000_000;
/// The longest unfinished escape sequence that a paint can hand over. The emulator keeps it in
/// memory, and a program can start one that never ends.
const UNFINISHED_BYTES: usize = 1 << 20;
/// The emulator cuts a title here, so one of this length can be incomplete.
const TITLE_BYTES: usize = 1024;
/// No client reports its cell size, so programs that draw pixels get this fixed one.
const CELL: (u32, u32) = (10, 20);

/// The default colors of the Ghostty app. A program that asks gets these, whatever theme the user
/// has: the answer must be the same with nobody attached.
const FOREGROUND: Rgb = Rgb { r: 0xff, g: 0xff, b: 0xff };
const BACKGROUND: Rgb = Rgb { r: 0x28, g: 0x2c, b: 0x34 };

/// What the program asked for while the emulator read its output. A panic in here would abort
/// the process.
#[derive(Default)]
struct Asked {
    replies: Vec<u8>,
    status: Option<ProgramStatus>,
}

impl OnPtyWrite for Asked {
    fn on_pty_write(&mut self, _: &Terminal<'_>, data: &[u8]) {
        self.replies.extend(data);
    }
}

impl OnSize for Asked {
    fn on_size(&mut self, t: &Terminal<'_>) -> Option<SizeReportSize> {
        Some(SizeReportSize {
            rows: t.rows().ok()?,
            columns: t.cols().ok()?,
            cell_width: CELL.0,
            cell_height: CELL.1,
        })
    }
}

impl OnProgramStatus for Asked {
    fn on_program_status(&mut self, _: &Terminal<'_>, report: Report) {
        // Records with an id are parts of the program's work, not the program.
        if !report.id().is_empty() {
            return;
        }
        let state = match report.state() {
            Ok(ProgramStatusState::Idle) => "idle",
            Ok(ProgramStatusState::Working) => "working",
            Ok(ProgramStatusState::Done) => "done",
            Ok(ProgramStatusState::Blocked) => "blocked",
            Ok(ProgramStatusState::Error) => "error",
            Ok(ProgramStatusState::Clear) => {
                self.status = None;
                return;
            }
            _ => return,
        };
        let kind = match report.kind() {
            Ok(ProgramStatusKind::Permission) => Some("permission"),
            Ok(ProgramStatusKind::Question) => Some("question"),
            Ok(ProgramStatusKind::Auth) => Some("auth"),
            _ => None,
        };
        self.status = Some(ProgramStatus { state: state.into(), kind: kind.map(String::from) });
    }
}

pub struct Screen {
    term: Terminal<'static>,
}

impl Screen {
    pub fn new(size: Size) -> io::Result<Screen> {
        Self::open(size).map_err(io::Error::other)
    }

    fn open(size: Size) -> Result<Screen> {
        let mut term = Terminal::new(size.cols, size.rows)?;
        term.set_scrollback_max_bytes(Some(SCROLLBACK_BYTES))?;
        term.set_continuation_max_bytes(UNFINISHED_BYTES)?;
        // Like the Ghostty app: an emoji of several code points is one character.
        term.set_default_mode(Mode::GRAPHEME_CLUSTER, true)?;
        term.set_default_fg_color(Some(FOREGROUND))?.set_default_bg_color(Some(BACKGROUND))?;
        term.set_default_cursor_color(Some(FOREGROUND))?;
        // `TERM` of the child. A program can ask for it.
        term.set_terminfo_name("xterm-256color")?;
        term.resize(size.cols, size.rows, CELL.0, CELL.1)?;
        term.register_effects(Asked::default())?
            .with_on_pty_write()?
            .with_on_size()?
            .with_on_program_status()?;
        Ok(Screen { term })
    }

    /// Returns the answers to queries in `data`. They belong in the PTY.
    pub fn write(&mut self, data: &[u8]) -> Vec<u8> {
        self.term.vt_write(data);
        self.replies()
    }

    /// A program can ask to hear about a new size in its input.
    pub fn resize(&mut self, size: Size) -> io::Result<Vec<u8>> {
        self.term.resize(size.cols, size.rows, CELL.0, CELL.1).map_err(io::Error::other)?;
        Ok(self.replies())
    }

    fn replies(&mut self) -> Vec<u8> {
        self.term.effect_handler_mut::<Asked>().map(|a| std::mem::take(&mut a.replies)).unwrap_or_default()
    }

    /// `None` also for a title that can be cut. The emulator ignores one that is not UTF-8 or much
    /// too long: then the title before it stays.
    pub fn title(&self) -> Option<String> {
        let title = self.term.title().ok().filter(|t| (1..TITLE_BYTES).contains(&t.len()))?;
        String::from_utf8(title.to_vec()).ok()
    }

    pub fn status(&self) -> Option<&ProgramStatus> {
        self.term.effect_handler::<Asked>().ok()?.status.as_ref()
    }

    /// The last `lines` rows with text, with the history above the screen.
    pub fn text(&self, lines: usize) -> io::Result<String> {
        let plain = || -> Result<Vec<u8>> {
            let mut f = Formatter::new(&self.term)?;
            f.set_format(Format::Plain)?.set_unwrap(false)?.set_trim(true)?;
            Ok(f.format_alloc(None)?.to_vec())
        };
        let text = String::from_utf8_lossy(&plain().map_err(io::Error::other)?).into_owned();
        let all: Vec<_> = text.trim_end().lines().collect();
        Ok(all[all.len().saturating_sub(lines)..].join("\n"))
    }

    /// VT bytes that give a terminal after a full reset the same content and state.
    ///
    /// Not covered: the saved cursor (DECSC), changed tab stops and palette colors, images,
    /// which rows are one long line, and an alternate screen that is not shown.
    pub fn paint(&mut self) -> io::Result<Vec<u8>> {
        let mut history = usize::MAX;
        loop {
            let out = self.paint_with(history).map_err(io::Error::other)?;
            if out.len() <= MAX_PAYLOAD || history == 0 {
                return Ok(out);
            }
            // Very colorful scrollback can be too large for one frame. The oldest lines go.
            history = history.min(self.term.total_rows().unwrap_or(0)) / 2;
        }
    }

    pub fn paint_without_history(&mut self) -> io::Result<Vec<u8>> {
        self.paint_with(0).map_err(io::Error::other)
    }

    /// How many bytes at the end of a paint are the start of a sequence or of a character. `None`:
    /// nobody knows, because it is too long.
    pub fn unfinished(&self) -> Option<usize> {
        self.term.continuation_alloc(None).ok().map(|b| b.map_or(0, |b| b.len()))
    }

    fn paint_with(&mut self, history: usize) -> Result<Vec<u8>> {
        let mut out = vec![];
        if self.term.active_screen()? == screen::Screen::Alternate {
            // The formatter writes only the active screen, so a copy of the terminal leaves the
            // alternate screen. CAN ends a sequence that is not complete.
            let copy = self.term.encode_snapshot_alloc(None)?.ok_or(Error::InvalidValue)?;
            let mut primary = Decoder::new_buf(&copy)?.decode()?;
            primary.vt_write(b"\x18\x1b[?1049l");
            let cursor = Extras::CURSOR | Extras::STYLE | Extras::HYPERLINK | Extras::PROTECTION;
            out = format(&primary, history, cursor | Extras::KITTY_KEYBOARD | Extras::CHARSETS)?;
            // The switch saves this cursor. Its colors and character sets end here.
            out.extend(b"\x1b[?1049h\x1b[0m\x1b]8;;\x1b\\\x1b[0\"q\x1b(B\x1b)B\x1b*B\x1b+B\x0f\x1b[H");
        }
        // The formatter writes the palette and the tab stops also when the program never changed
        // them. That would replace the colors of the user's theme.
        let extras = Extras::ALL.difference(Extras::PALETTE | Extras::TABSTOPS);
        let screen = format(&self.term, history, extras)?;
        // Not wanted: a second switch of the screen, 132 columns (that clears), and synchronized
        // output (that freezes).
        out.extend(without(
            &screen,
            &[b"\x1b[?47h", b"\x1b[?1047h", b"\x1b[?1049h", b"\x1b[?1048h", b"\x1b[?3h", b"\x1b[?2026h"],
        ));
        out.extend(self.cursor_style()?);
        let title = self.term.title()?;
        if !title.is_empty() {
            out.extend([b"\x1b]2;", title, b"\x1b\\"].concat());
        }
        // If the sequence is too long to keep, its rest shows up as text.
        out.extend(self.term.continuation_alloc(None).ok().flatten().map(|b| b.to_vec()).unwrap_or_default());
        Ok(out)
    }

    /// Empty for the default, so the user's own cursor stays.
    fn cursor_style(&self) -> Result<Vec<u8>> {
        let mut state = RenderState::new()?;
        let state = state.update(&self.term)?;
        let shape = match state.cursor_visual_style()? {
            CursorStyle::Underline => 4,
            CursorStyle::Bar => 6,
            _ => 2,
        };
        let code = shape - i32::from(state.cursor_blinking()?);
        Ok(if code == 2 { vec![] } else { format!("\x1b[{code} q").into_bytes() })
    }
}

/// The active screen of `t` with up to `history` lines above it.
fn format(t: &Terminal<'_>, history: usize, extras: Extras) -> Result<Vec<u8>> {
    let mut f = Formatter::new(t)?;
    // Without trim the rows below the last text are there, so the cursor position is right.
    // Unwrap would join long lines again, but it loses blank cells at the end of a wrapped row.
    f.set_format(Format::Vt)?.set_unwrap(false)?.set_trim(false)?.set_extras(extras)?;
    let skip = t.scrollback_rows()?.saturating_sub(history);
    if skip > 0 {
        let start = t.grid_ref(Point::Screen(Coordinate { x: 0, y: skip as u32 }))?;
        let end = t.grid_ref(Point::Active(Coordinate { x: t.cols()? - 1, y: t.rows()? as u32 - 1 }))?;
        f.set_selection(Some(Selection::new(t, start, end, false)))?;
    }
    Ok(f.format_alloc(None)?.to_vec())
}

/// The program's text cannot contain these: the formatter writes no raw ESC from cells.
fn without(data: &[u8], sequences: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut rest = data;
    while let Some(esc) = rest.iter().position(|b| *b == 0x1b) {
        out.extend(&rest[..esc]);
        rest = &rest[esc..];
        match sequences.iter().find(|s| rest.starts_with(s)) {
            Some(s) => rest = &rest[s.len()..],
            None => {
                out.push(0x1b);
                rest = &rest[1..];
            }
        }
    }
    out.extend(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: Size = Size { cols: 20, rows: 6 };

    fn text(t: &Terminal) -> String {
        let mut f = Formatter::new(t).unwrap();
        f.set_format(Format::Vt).unwrap().set_extras(Extras::NONE).unwrap();
        let text = String::from_utf8(f.format_alloc(None).unwrap().to_vec()).unwrap();
        // A wide character that did not fit leaves a special blank cell that looks like a space. So
        // spaces and colors at the end of a row do not count.
        let end = |mut l: &str| {
            loop {
                l = l.trim_end();
                match l.rfind("\x1b[") {
                    Some(at) if l[at + 2..].trim_matches(|c: char| c.is_ascii_digit() || c == ';') == "m" => {
                        l = &l[..at];
                    }
                    _ => return l.to_string(),
                }
            }
        };
        text.lines().map(end).collect::<Vec<_>>().join("\n")
    }

    /// Everything that a user or the program could notice.
    fn state(s: &Screen) -> String {
        let t = &s.term;
        let modes: Vec<bool> = [1, 5, 6, 7, 25, 1000, 1002, 1003, 1004, 1006, 2004]
            .iter()
            .map(|n| t.mode(Mode::new(*n, libghostty_vt::mode::Kind::Dec)).unwrap())
            .chain([t.mode(Mode::INSERT).unwrap()])
            .collect();
        format!(
            "screen {:?} cursor {:?} wrap {} history {} modes {modes:?} title {:?} keys {:?} style {:?} {:?}\n{}",
            t.active_screen().unwrap(),
            (t.cursor_x().unwrap(), t.cursor_y().unwrap()),
            t.is_cursor_pending_wrap().unwrap(),
            t.scrollback_rows().unwrap(),
            String::from_utf8_lossy(t.title().unwrap()),
            t.kitty_keyboard_flags().unwrap(),
            t.cursor_style().unwrap(),
            s.cursor_style().unwrap(),
            text(t)
        )
    }

    /// Writes `before`, paints a new screen, and then both must agree now and after `after`.
    fn check(before: &[u8], after: &[&[u8]]) {
        let mut a = Screen::new(SIZE).unwrap();
        a.write(before);
        let mut b = Screen::new(SIZE).unwrap();
        let paint = a.paint().unwrap();
        assert!(b.write(&paint).is_empty(), "a paint asks nothing");
        for bytes in [&[b"" as &[u8]], after].concat() {
            a.write(bytes);
            b.write(bytes);
            let (before, paint) = (String::from_utf8_lossy(before), String::from_utf8_lossy(&paint));
            assert_eq!(state(&a), state(&b), "\nbefore {before:?}\nthen {bytes:?}\npaint {paint:?}");
        }
    }

    #[test]
    fn a_paint_continues_exactly() {
        const LINES: &[u8] = b"1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7\r\n8\r\n";
        let lines = |rest: &[u8]| [LINES, rest].concat();
        check(&lines(b"\x1b[2J\x1b[H$ "), &[b"ls\r\n"]); // history above an empty screen
        check(&lines(b"\r\n\r\n\r\n\x1b[2;3H"), &[b"x"]);
        check(&lines(b"a line that is longer than one row of it"), &[b"!", b"\r\nx"]);
        check(b"exactly twenty chars", &[b"!"]); // the wrap is pending
        check(b"exactly twenty\xe4\xb8\x8a\xe4\xb8\x8a\xe4\xb8\x8a", &[b"!"]);
        check(b"\x1b[2;4r\x1b[?6h\x1b[2;2Hhi\x1b[4h", &[b"a\r\nb\r\nc\r\nd", b"\x1b[1;1Hz"]);
        check(b"\x1b[?7lno wrap here, so this line is cut", &[b"x\r\ny"]);
        check(b"\x1b[31;1mred\x1b[?25l\x1b[5 q\x1b]2;a title\x07\x1b[>5u\x1b[?1;1003;1006;2004h", &[b" x"]);
        check(b"\x1b(0lqqk\x1b(B \x1b(0", &[b"mqqj"]);
    }

    #[test]
    fn the_hidden_primary_screen_survives() {
        let before = b"one\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7\r\n\x1b[32mgreen> \x1b[?1049h\x1b[2J\x1b[3;3H\x1b[44mfull\x1b[?1000h";
        check(before, &[b" screen", b"\x1b[?1000l\x1b[?1049l", b"after\r\n"]);
        check(b"a\x1b[?47hb", &[b"c", b"\x1b[?47ld"]);
    }

    /// The paint can come at any byte of the output.
    #[test]
    fn output_is_cut_anywhere() {
        let all = "ş上\x1b[1;38;2;1;2;3mx\x1b]2;title\x1b\\\x1b[?1049h\x1b[2;2Hü\x1bP+q\x1b\\\x1b[?1049l\x1b]8;;http://a\x1b\\l\x1b]8;;\x1b\\."
            .as_bytes();
        for cut in 0..=all.len() {
            check(&all[..cut], &[&all[cut..]]);
        }
    }

    /// Random programs, always the same ones.
    #[test]
    fn random_output_survives() {
        const PARTS: &[&str] = &[
            "a",
            "word ",
            "a longer piece of text ",
            "上",
            "ş",
            "👩‍👩‍👧",
            "\r\n",
            "\r\n",
            "\n",
            "\r",
            "\t",
            "\x08",
            "\x1b[H",
            "\x1b[2J",
            "\x1b[K",
            "\x1b[1J",
            "\x1b[3;5H",
            "\x1b[6;20H",
            "\x1b[A",
            "\x1b[2L",
            "\x1b[M",
            "\x1b[3P",
            "\x1b[2@",
            "\x1b[S",
            "\x1b[T",
            "\x1bM",
            "\x1b[31m",
            "\x1b[0m",
            "\x1b[1;4;48;5;20m",
            "\x1b[7m",
            "\x1b[2;5r",
            "\x1b[r",
            "\x1b[4h",
            "\x1b[4l",
            "\x1b[?7l",
            "\x1b[?7h",
            "\x1b[?25l",
            "\x1b[?2026h",
            "\x1b[3J",
            ON,
            OFF,
        ];
        const ON: &str = "\x1b[?1049h";
        const OFF: &str = "\x1b[?1049l";
        let mut seed = 7u32;
        let mut random = |n: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % n
        };
        for _ in 0..3000 {
            let len = random(40);
            let before: String = (0..len).map(|_| PARTS[random(PARTS.len())]).collect();
            // After the paint the program only leaves the alternate screen if it was there. The
            // other switches show the state that a paint does not cover.
            let mut more = || (0..5).map(|_| PARTS[random(PARTS.len() - 2)]).collect::<String>();
            let leave = if before.rfind(ON) > before.rfind(OFF) { OFF } else { "" };
            let after = [more(), leave.into(), more()];
            check(before.as_bytes(), &after.each_ref().map(|s| s.as_bytes()));
        }
    }

    #[test]
    fn queries_and_status() {
        let mut s = Screen::new(SIZE).unwrap();
        let replies = s.write(b"abc\x1b[6n\x1b[c\x1b[18t\x1b]7501;?\x1b\\");
        let replies = String::from_utf8(replies).unwrap();
        assert!(replies.contains("\x1b[1;4R") && replies.contains("\x1b[?62;22c"), "{replies:?}");
        assert!(replies.contains("\x1b[8;6;20t") && replies.contains("\x1b]7501;?:"), "{replies:?}");
        // With the terminator of the question, and a paint does not set the user's colors.
        assert_eq!(s.write(b"\x1b]10;?\x07"), b"\x1b]10;rgb:ffff/ffff/ffff\x07");
        assert_eq!(s.write(b"\x1b]11;?\x1b\\"), b"\x1b]11;rgb:2828/2c2c/3434\x1b\\");
        assert!(!String::from_utf8(s.paint().unwrap()).unwrap().contains("\x1b]1"));
        s.write(b"\x1b]11;#010203\x07");
        assert_eq!(s.write(b"\x1b]11;?\x07"), b"\x1b]11;rgb:0101/0202/0303\x07");
        assert_eq!(s.status(), None);
        s.write(b"\x1b]7501;state=blocked:kind=auth\x1b\\\x1b]7501;state=working:id=part\x1b\\");
        assert_eq!(s.status().unwrap().state, "blocked");
        assert_eq!(s.status().unwrap().kind.as_deref(), Some("auth"));
        s.write(b"\x1b]7501;state=idle\x1b\\");
        assert_eq!(s.status(), Some(&ProgramStatus { state: "idle".into(), kind: None }));
        s.write(b"\x1bc");
        assert_eq!(s.status(), None);
    }

    #[test]
    fn a_paint_always_fits_in_a_frame() {
        let mut s = Screen::new(Size { cols: 300, rows: 50 }).unwrap();
        let mut line = String::new();
        for i in 0..300 {
            line += &format!("\x1b[38;2;{};{};{}mx", i % 256, i / 2, 255 - i % 256);
        }
        for _ in 0..20_000 {
            s.write(line.as_bytes());
        }
        let paint = s.paint().unwrap();
        assert!(paint.len() <= MAX_PAYLOAD && paint.len() > MAX_PAYLOAD / 8);
        s.write(b"\x1b[?1049h");
        s.paint().unwrap();
    }
}
