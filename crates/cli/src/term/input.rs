//! Pure ANSI / SGR-1006 mouse and keyboard byte-stream parser.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    CtrlC,
    Esc,
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseKind {
    Down(MouseButton),
    Up(MouseButton),
    Drag(MouseButton),
    WheelUp,
    WheelDown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseEvent {
    /// 0-based terminal column and row.
    pub col: u16,
    pub row: u16,
    pub kind: MouseKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputEvent {
    Key(Key),
    Mouse(MouseEvent),
}

/// Incremental parser turning raw terminal stdin chunks into `InputEvent`s.
#[derive(Default)]
pub struct InputParser {
    buf: Vec<u8>,
}

impl InputParser {
    pub fn push(&mut self, bytes: &[u8], out: &mut Vec<InputEvent>) {
        self.buf.extend_from_slice(bytes);
        self.drain(out, false);
    }

    /// Flush a bare trailing ESC byte if no continuation arrived.
    pub fn flush_escape(&mut self, out: &mut Vec<InputEvent>) {
        self.drain(out, true);
    }

    fn drain(&mut self, out: &mut Vec<InputEvent>, flush_esc: bool) {
        let mut i = 0;
        while i < self.buf.len() {
            let b = self.buf[i];
            if b == 0x03 {
                out.push(InputEvent::Key(Key::CtrlC));
                i += 1;
                continue;
            }
            if b == 0x1b {
                if i + 1 == self.buf.len() {
                    if flush_esc {
                        out.push(InputEvent::Key(Key::Esc));
                        i += 1;
                    }
                    break;
                }
                if self.buf[i + 1] == b'[' {
                    // CSI sequence: wait until a final byte in 0x40..=0x7e arrives.
                    if let Some(end_rel) = self.buf[i + 2..].iter().position(|&x| (0x40..=0x7e).contains(&x)) {
                        let end = i + 2 + end_rel;
                        if let Some(ev) = parse_csi(&self.buf[i + 2..end], self.buf[end]) {
                            out.push(ev);
                        }
                        i = end + 1;
                        continue;
                    }
                    // Guard against malformed endless CSI.
                    if self.buf.len() - i > 64 {
                        i += 2;
                        continue;
                    }
                    break;
                }
                if self.buf[i + 1] == b'O' {
                    // SS3 arrow keys (application cursor mode).
                    if i + 2 >= self.buf.len() {
                        break;
                    }
                    if let Some(k) = arrow_key(self.buf[i + 2]) {
                        out.push(InputEvent::Key(k));
                    }
                    i += 3;
                    continue;
                }
                out.push(InputEvent::Key(Key::Esc));
                i += 1;
                continue;
            }
            if b < 0x80 {
                if (0x20..=0x7e).contains(&b) {
                    out.push(InputEvent::Key(Key::Char(b as char)));
                }
                i += 1;
                continue;
            }
            // Skip multi-byte UTF-8 sequences cleanly if the user types non-ASCII.
            let expected = if b & 0xE0 == 0xC0 {
                2
            } else if b & 0xF0 == 0xE0 {
                3
            } else if b & 0xF8 == 0xF0 {
                4
            } else {
                1
            };
            if i + expected > self.buf.len() {
                break;
            }
            if let Ok(s) = std::str::from_utf8(&self.buf[i..i + expected])
                && let Some(ch) = s.chars().next()
            {
                out.push(InputEvent::Key(Key::Char(ch)));
            }
            i += expected;
        }
        if i > 0 {
            self.buf.drain(..i);
        }
    }
}

fn arrow_key(b: u8) -> Option<Key> {
    match b {
        b'A' => Some(Key::Up),
        b'B' => Some(Key::Down),
        b'C' => Some(Key::Right),
        b'D' => Some(Key::Left),
        _ => None,
    }
}

fn parse_csi(params: &[u8], final_byte: u8) -> Option<InputEvent> {
    if params.is_empty() {
        return arrow_key(final_byte).map(InputEvent::Key);
    }
    // SGR 1006 mouse: `<Cb;Cx;CyM` or `<Cb;Cx;Cym`
    if params.first() == Some(&b'<') && (final_byte == b'M' || final_byte == b'm') {
        let s = std::str::from_utf8(&params[1..]).ok()?;
        let mut parts = s.split(';');
        let cb: u16 = parts.next()?.parse().ok()?;
        let cx: u16 = parts.next()?.parse().ok()?;
        let cy: u16 = parts.next()?.parse().ok()?;
        let col = cx.saturating_sub(1);
        let row = cy.saturating_sub(1);
        let release = final_byte == b'm';
        let motion = (cb & 32) != 0;
        let wheel = (cb & 64) != 0;
        let btn_code = cb & 3;
        let kind = if wheel {
            match btn_code {
                0 => MouseKind::WheelUp,
                1 => MouseKind::WheelDown,
                _ => return None,
            }
        } else {
            let btn = match btn_code {
                0 => MouseButton::Left,
                1 => MouseButton::Middle,
                2 => MouseButton::Right,
                _ => return None,
            };
            if release {
                MouseKind::Up(btn)
            } else if motion {
                MouseKind::Drag(btn)
            } else {
                MouseKind::Down(btn)
            }
        };
        return Some(InputEvent::Mouse(MouseEvent { col, row, kind }));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_arrows_keys_and_sgr_mouse_across_chunks() {
        let mut p = InputParser::default();
        let mut out = Vec::new();
        p.push(b"\x1b[A\x1b[D+-bq\x1b[<64;42;", &mut out);
        assert_eq!(
            out,
            vec![
                InputEvent::Key(Key::Up),
                InputEvent::Key(Key::Left),
                InputEvent::Key(Key::Char('+')),
                InputEvent::Key(Key::Char('-')),
                InputEvent::Key(Key::Char('b')),
                InputEvent::Key(Key::Char('q')),
            ]
        );
        out.clear();
        // Complete the split SGR wheel-up packet, plus left down, drag, up, right drag.
        p.push(b"15M\x1b[<0;10;5M\x1b[<32;12;6M\x1b[<0;12;6m\x1b[<34;20;8M", &mut out);
        assert_eq!(
            out,
            vec![
                InputEvent::Mouse(MouseEvent { col: 41, row: 14, kind: MouseKind::WheelUp }),
                InputEvent::Mouse(MouseEvent { col: 9, row: 4, kind: MouseKind::Down(MouseButton::Left) }),
                InputEvent::Mouse(MouseEvent { col: 11, row: 5, kind: MouseKind::Drag(MouseButton::Left) }),
                InputEvent::Mouse(MouseEvent { col: 11, row: 5, kind: MouseKind::Up(MouseButton::Left) }),
                InputEvent::Mouse(MouseEvent { col: 19, row: 7, kind: MouseKind::Drag(MouseButton::Right) }),
            ]
        );
    }
}
