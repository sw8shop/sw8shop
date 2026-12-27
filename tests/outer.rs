//! The user's terminal around `sw8shop attach`, only as far as queries need it.

/// Colors that no default has, so a failure shows who answered.
const FOREGROUND: &str = "1212/3434/5656";
const BACKGROUND: &str = "a1a1/b2b2/c3c3";

/// Finds the queries in a program's output, also when they arrive in pieces.
pub struct Outer {
    /// An escape sequence whose end did not arrive yet.
    open: Vec<u8>,
    /// The last absolute cursor position. Text does not move it: the tests ask right after a move.
    cursor: String,
}

impl Default for Outer {
    fn default() -> Outer {
        Outer { open: Vec::new(), cursor: "1;1".into() }
    }
}

impl Outer {
    pub fn answers(&mut self, output: &[u8]) -> Vec<u8> {
        let mut answers = String::new();
        for b in output {
            if *b == 0x1b && !self.open.starts_with(b"\x1b]") {
                self.open = vec![*b];
            } else if !self.open.is_empty() {
                self.open.push(*b);
                let end = match self.open[1] {
                    b'[' => self.open.len() > 2 && (0x40..=0x7e).contains(b),
                    b']' => *b == 0x07 || self.open.ends_with(b"\x1b\\"),
                    _ => true,
                };
                if end {
                    let sequence = std::mem::take(&mut self.open);
                    answers += &self.answer(&String::from_utf8_lossy(&sequence[1..]));
                }
            }
        }
        answers.into_bytes()
    }

    fn answer(&mut self, sequence: &str) -> String {
        let string = sequence.trim_end_matches(['\x07', '\x1b', '\\']);
        match string {
            "[6n" => format!("\x1b[{}R", self.cursor),
            "[?6n" => format!("\x1b[?{}R", self.cursor),
            "[5n" => "\x1b[0n".into(),
            "[c" | "[0c" => "\x1b[?62;22c".into(),
            "[>c" | "[>0c" => "\x1b[>1;10;0c".into(),
            "]10;?" => format!("\x1b]10;rgb:{FOREGROUND}\x1b\\"),
            "]11;?" => format!("\x1b]11;rgb:{BACKGROUND}\x1b\\"),
            "]7501;?" => "\x1b]7501;?:states=idle,working\x1b\\".into(),
            _ => {
                if let Some(to) = string.strip_prefix('[').and_then(|s| s.strip_suffix('H')) {
                    self.cursor = if to.contains(';') { to.into() } else { "1;1".into() };
                }
                String::new()
            }
        }
    }
}
