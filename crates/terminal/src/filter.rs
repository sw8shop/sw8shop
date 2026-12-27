//! Removes the queries that the daemon answers from the output for the user's terminal, and the
//! request of conpty on Windows for its own key encoding.
//!
//! To drop the answer of the user's terminal is not enough: the cursor report `CSI 1;2R` is also Shift-F3.
//! The parser follows the one of the emulator, so both see the same sequences.

/// The longest list of colors that is kept in memory to look for queries. A program can send one
/// without end. Nothing real comes close.
const LIMIT: usize = 64 << 10;

#[derive(Default, Clone, Copy, PartialEq)]
enum State {
    #[default]
    Text,
    Esc,
    Csi,
    Dcs,
    Osc,
    /// The rest of a string. `osc`: BEL ends it.
    Pass {
        osc: bool,
    },
    Drop {
        osc: bool,
    },
}

#[derive(Default)]
pub struct Filter {
    state: State,
    /// The start of a sequence that can still become a query.
    held: Vec<u8>,
}

impl Filter {
    /// `data` can start and stop in the middle of a sequence.
    pub fn read(&mut self, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len());
        for &b in data {
            match (b, self.state) {
                // ESC ends every string. The `\` after it is then a sequence without an effect.
                (0x1b, state) => {
                    if state == State::Osc {
                        out.extend(without_queries(&self.held, b""));
                    }
                    self.held = vec![b];
                    self.state = State::Esc;
                }
                // CAN and SUB cancel.
                (0x18 | 0x1a, _) => {
                    self.held.clear();
                    self.state = State::Text;
                    out.push(b);
                }
                (_, State::Text) => out.push(b),
                (0x07, State::Pass { osc: true }) => {
                    out.push(b);
                    self.state = State::Text;
                }
                (_, State::Pass { .. }) => out.push(b),
                (0x07, State::Drop { osc: true }) => self.state = State::Text,
                (_, State::Drop { .. }) => {}
                (0x07, State::Osc) => {
                    out.extend(without_queries(&self.held, b"\x07"));
                    self.next(State::Text);
                }
                // Other control characters work also inside of a sequence, but not in a string.
                (..0x20, State::Esc | State::Csi) => out.push(b),
                (..0x20, _) => {}
                (_, state) => {
                    self.held.push(b);
                    if self.held.len() > LIMIT {
                        self.next(State::Drop { osc: state == State::Osc });
                    } else if let Some(next) = self.decide(b) {
                        if !matches!(next, State::Drop { .. }) && !is_query(&self.held) {
                            out.extend(&self.held);
                        }
                        self.next(next);
                    }
                }
            }
        }
        out
    }

    fn next(&mut self, state: State) {
        self.state = state;
        self.held.clear();
    }

    /// What follows, when `held` is enough to know it.
    fn decide(&mut self, b: u8) -> Option<State> {
        match (self.state, b) {
            (State::Esc, b'[') => self.state = State::Csi,
            (State::Esc, b'P') => self.state = State::Dcs,
            (State::Esc, b']') => self.state = State::Osc,
            (State::Esc, b'X' | b'^' | b'_') => return Some(State::Pass { osc: false }),
            (State::Esc, _) | (State::Csi, 0x40..=0x7e | 0x80..) => return Some(State::Text),
            (State::Dcs, 0x40..=0x7e | 0x80..) => {
                // DECRQSS and XTGETTCAP.
                let query = self.held.ends_with(b"$q") || self.held.ends_with(b"+q");
                return Some(if query { State::Drop { osc: false } } else { State::Pass { osc: false } });
            }
            (State::Osc, b';') if HELD.contains(&code(&self.held)) => {}
            (State::Osc, b'0'..=b'9') => {}
            (State::Osc, _) if !self.held.contains(&b';') => return Some(State::Pass { osc: true }),
            (State::Osc, b';') if self.held.iter().filter(|b| **b == b';').count() == 1 => {
                return Some(State::Pass { osc: true });
            }
            _ => {}
        }
        None
    }
}

/// Palette, foreground, background, cursor, kitty colors, kitty clipboard and program status.
const HELD: [&[u8]; 7] = [b"4", b"10", b"11", b"12", b"21", b"5522", b"7501"];

/// The number of an OSC.
fn code(osc: &[u8]) -> &[u8] {
    osc[2..].split(|b| *b == b';').next().unwrap_or_default()
}

/// A complete `ESC Z` or CSI sequence that only asks, or that turns win32-input-mode on or off.
/// conpty asks the daemon's emulator for that mode, which ignores it. A Windows console would encode
/// the user's keys with it, the detach key too.
fn is_query(seq: &[u8]) -> bool {
    if seq == b"\x1bZ" {
        return true;
    }
    let Some((last, params)) = seq.strip_prefix(b"\x1b[").and_then(|s| s.split_last()) else { return false };
    let (mark, params) = match params {
        [mark @ b'<'..=b'?', rest @ ..] => (*mark, rest),
        _ => (0, params),
    };
    let plain = params.iter().all(|b| matches!(b, b'0'..=b';'));
    match (last, mark) {
        (b'c', _) => plain,
        // The daemon does not know if the user's colors are dark or light.
        (b'n', 0 | b'?') => plain && params != b"996",
        (b'p', 0 | b'?') => params.ends_with(b"$"),
        (b'q', b'>') | (b'u' | b'm', b'?') => plain,
        (b'h' | b'l', b'?') => params == b"9001",
        // Sizes, positions and titles. The others change the window.
        (b't', 0) => matches!(
            params.split(|b| *b == b';').next(),
            Some(b"11" | b"13" | b"14" | b"15" | b"16" | b"18" | b"19" | b"20" | b"21")
        ),
        _ => false,
    }
}

/// One OSC can set some colors and ask for others. `end` is its terminator, if it has one here.
fn without_queries(osc: &[u8], end: &[u8]) -> Vec<u8> {
    let code = code(osc);
    let fields: Vec<&[u8]> = osc[2..].split(|b| *b == b';').skip(1).collect();
    let kept: Vec<&[u8]> = match code {
        b"4" => fields.chunks(2).filter(|f| f.get(1) != Some(&&b"?"[..])).flatten().copied().collect(),
        b"21" => fields.iter().filter(|f| !f.ends_with(b"=?")).copied().collect(),
        b"10" | b"11" | b"12" => return without_color_queries(osc, code, &fields, end),
        b"7501" if fields == [b"?"] => vec![],
        // The daemon refuses all clipboard requests of this kind.
        b"5522" => vec![],
        _ => fields.clone(),
    };
    if kept.len() == fields.len() {
        return [osc, end].concat();
    }
    if kept.is_empty() {
        return vec![];
    }
    [b"\x1b]", code, b";", &kept.join(&b';'), end].concat()
}

/// Each further field is for the next code: `10;?;red` asks for the foreground and sets the
/// background. The daemon does not answer for 13 and higher.
fn without_color_queries(osc: &[u8], code: &[u8], fields: &[&[u8]], end: &[u8]) -> Vec<u8> {
    let first = 10 + usize::from(code[1] - b'0');
    let kept: Vec<_> = (first..).zip(fields).filter(|(n, f)| *n > 12 || **f != b"?").collect();
    if kept.len() == fields.len() {
        return [osc, end].concat();
    }
    kept.iter().flat_map(|(n, f)| [format!("\x1b]{n};").as_bytes(), f, b"\x1b\\"].concat()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::Screen;
    use sw8_protocol::Size;

    /// In one piece and in single bytes.
    fn check(input: &[u8], expected: &[u8]) {
        let show = |b: &[u8]| b.escape_ascii().to_string();
        assert_eq!(show(&Filter::default().read(input)), show(expected), "{}", show(input));
        let mut f = Filter::default();
        let pieces: Vec<u8> = input.chunks(1).flat_map(|b| f.read(b)).collect();
        assert_eq!(show(&pieces), show(expected), "in pieces: {}", show(input));
    }

    const QUERIES: &[&[u8]] = &[
        b"\x1b[6n",
        b"\x1b[5n",
        b"\x1b[?6n",
        b"\x1b[?998n",
        b"\x1b[c",
        b"\x1b[0c",
        b"\x1b[>c",
        b"\x1b[=c",
        b"\x1bZ",
        b"\x1b[>q",
        b"\x1b[>0q",
        b"\x1b[?u",
        b"\x1b[?4m",
        b"\x1b[?2026$p",
        b"\x1b[4$p",
        b"\x1b[14t",
        b"\x1b[16t",
        b"\x1b[18t",
        b"\x1bP$qm\x1b\\",
        b"\x1bP+q544E\x1b\\",
        b"\x1b]4;1;?\x07",
        b"\x1b]10;?\x07",
        b"\x1b]11;?\x1b\\",
        b"\x1b]12;?\x07",
        b"\x1b]10;?;?\x07",
        b"\x1b]21;1=?\x07",
        b"\x1b]7501;?\x07",
        b"\x1b]5522;type=read;Lg==\x07",
    ];

    #[test]
    fn the_daemon_answers_what_is_removed() {
        for query in QUERIES {
            let mut screen = Screen::new(Size { cols: 20, rows: 5 }).unwrap();
            assert!(!screen.write(query).is_empty(), "{}", query.escape_ascii());
            // The end of a string stays, and alone it does nothing.
            let rest: &[u8] = if query.ends_with(b"\x1b\\") { b"\x1b\\" } else { b"" };
            check(&[b"a", *query, b"b"].concat(), &[b"a", rest, b"b"].concat());
        }
        // A control character in a sequence still works, and ESC starts again.
        check(b"a\x1b[6\nnb\x1b[3\x1b[6nc\x1b\x1b[6nd", b"a\nbcd");
        check(b"\x1b]4;1;?;2;red;3;?\x07x", b"\x1b]4;2;red\x07x");
        check(b"\x1b]10;?;red;?;?\x07x", b"\x1b]11;red\x1b\\\x1b]13;?\x1b\\x");
        check(b"\x1b]21;1=?;2=red\x1b\\x", b"\x1b]21;2=red\x1b\\x");
        check(b"a\x1b[?9001hb\x1b[?9001lc\x1b[?1004h", b"abc\x1b[?1004h");
    }

    #[test]
    fn everything_else_stays() {
        for output in [
            "text ş上\r\n\x07\x1b7\x1b(0q\x1b(B\x1b[6;6H\x1b[31m\x1b[>4;2m\x1b[>4n\x1b[?1049h\x1b[2 q\x1b[!p\x1b[\"q",
            "\x1b[?996n\x1b[u\x1b[>1u\x1b[<u\x1b[8;24;80t\x1b[22;0t\x1b[?1;2$r",
            "\x1b]0;[6n ş上\x07\x1b]8;;http://a/?b;?\x1b\\l\x1b]8;;\x1b\\\x1b]52;c;?\x07\x1b]112\x07\x1b]4;1;red\x07",
            "\x1b]7501;state=idle\x1b\\\x1b]10;red;blue\x07\x1b]13;?\x07\x1b]2;4;1;?\x07",
            "\x1bPq#0;2;0;0;0\x07~\x1b\\\x1b_Ga=T;AAAA\x07\x1b\\x\x18\x1b]2;open",
        ] {
            check(output.as_bytes(), output.as_bytes());
        }
        check(b"\x1b]4;1;?\x18\x1b[6\x1a6n", b"\x18\x1a6n");
    }
}
