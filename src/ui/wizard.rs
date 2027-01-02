//! Zero-dependency Clack-style inline setup wizard renderer.
//!
//! Draws an interactive vertical timeline rail in normal terminal scrollback
//! (no alternate screen buffer) using `libc::termios` and `libc::poll`, while
//! honouring `Terminal` colour settings, `NO_COLOR`, narrow SSH widths, and
//! an automatic ASCII fallback on `TERM=dumb` or non-UTF-8 locales.

use super::layout::clean;
use super::{Terminal, Tone, output, terminal};
use crate::{AppResult, Error, process};
use std::io::{self, IsTerminal, Read, Write};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Glyphs {
    pub top: &'static str,
    pub bar: &'static str,
    pub bottom: &'static str,
    pub active: &'static str,
    pub done: &'static str,
    pub warn: &'static str,
    pub cancel: &'static str,
    pub ok: &'static str,
    pub radio_on: &'static str,
    pub radio_off: &'static str,
    pub check_on: &'static str,
    pub check_off: &'static str,
    pub dot: &'static str,
    pub mask: char,
}

impl Glyphs {
    pub const UTF8: Self = Self {
        top: "┌",
        bar: "│",
        bottom: "└",
        active: "◆",
        done: "◇",
        warn: "▲",
        cancel: "■",
        ok: "✓",
        radio_on: "●",
        radio_off: "○",
        check_on: "◼",
        check_off: "◻",
        dot: "·",
        mask: '•',
    };

    pub const ASCII: Self = Self {
        top: "+",
        bar: "|",
        bottom: "+",
        active: "*",
        done: "o",
        warn: "!",
        cancel: "x",
        ok: "+",
        radio_on: "(*)",
        radio_off: "( )",
        check_on: "[x]",
        check_off: "[ ]",
        dot: "-",
        mask: '*',
    };

    pub fn detect() -> &'static Self {
        let term = std::env::var("TERM").ok();
        let locale = std::env::var("LC_ALL")
            .ok()
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var("LC_CTYPE").ok().filter(|v| !v.is_empty()))
            .or_else(|| std::env::var("LANG").ok().filter(|v| !v.is_empty()));
        Self::from_env(term.as_deref(), locale.as_deref())
    }

    pub fn from_env(term: Option<&str>, locale: Option<&str>) -> &'static Self {
        if term == Some("dumb") {
            return &Self::ASCII;
        }
        if let Some(loc) = locale {
            let upper = loc.to_ascii_uppercase();
            if !upper.contains("UTF-8") && !upper.contains("UTF8") {
                return &Self::ASCII;
            }
        }
        &Self::UTF8
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Key {
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Enter,
    Backspace,
    Delete,
    Tab,
    Esc,
    CtrlC,
    CtrlD,
    ClearLine,
    Char(char),
    Unknown,
}

/// Pure byte-slice key decoder. When `more_expected` is false (timeout elapsed
/// after a leading `ESC`), a standalone `0x1b` decodes as `Key::Esc`.
pub(crate) fn decode_key_bytes(buf: &[u8], esc_timed_out: bool) -> Option<(Key, usize)> {
    let &b0 = buf.first()?;
    match b0 {
        0x03 => Some((Key::CtrlC, 1)),
        0x04 => Some((Key::CtrlD, 1)),
        b'\r' | b'\n' => Some((Key::Enter, 1)),
        0x7f | 0x08 => Some((Key::Backspace, 1)),
        b'\t' => Some((Key::Tab, 1)),
        0x01 => Some((Key::Home, 1)),
        0x05 => Some((Key::End, 1)),
        0x15 => Some((Key::ClearLine, 1)),
        0x1b => {
            if buf.len() == 1 {
                return esc_timed_out.then_some((Key::Esc, 1));
            }
            match buf[1] {
                b'[' => {
                    for (idx, &byte) in buf[2..].iter().enumerate() {
                        if (0x40..=0x7e).contains(&byte) {
                            let params = std::str::from_utf8(&buf[2..2 + idx]).unwrap_or_default();
                            let consumed = 3 + idx;
                            let key = match byte {
                                b'A' => Key::Up,
                                b'B' => Key::Down,
                                b'C' => Key::Right,
                                b'D' => Key::Left,
                                b'H' => Key::Home,
                                b'F' => Key::End,
                                b'~' => match params.split(';').next().unwrap_or_default() {
                                    "1" | "7" => Key::Home,
                                    "4" | "8" => Key::End,
                                    "3" => Key::Delete,
                                    _ => Key::Unknown,
                                },
                                _ => Key::Unknown,
                            };
                            return Some((key, consumed));
                        }
                        if idx >= 14 {
                            return Some((Key::Unknown, 2 + idx + 1));
                        }
                    }
                    esc_timed_out.then_some((Key::Unknown, buf.len()))
                }
                b'O' => {
                    if buf.len() < 3 {
                        return esc_timed_out.then_some((Key::Unknown, 2));
                    }
                    let key = match buf[2] {
                        b'A' => Key::Up,
                        b'B' => Key::Down,
                        b'C' => Key::Right,
                        b'D' => Key::Left,
                        b'H' => Key::Home,
                        b'F' => Key::End,
                        _ => Key::Unknown,
                    };
                    Some((key, 3))
                }
                _ => Some((Key::Esc, 1)),
            }
        }
        0x20..=0x7e => Some((Key::Char(b0 as char), 1)),
        0x80.. => {
            let need = if b0 & 0b1110_0000 == 0b1100_0000 {
                2
            } else if b0 & 0b1111_0000 == 0b1110_0000 {
                3
            } else if b0 & 0b1111_1000 == 0b1111_0000 {
                4
            } else {
                return Some((Key::Unknown, 1));
            };
            if buf.len() < need {
                return esc_timed_out.then_some((Key::Unknown, buf.len()));
            }
            match std::str::from_utf8(&buf[..need]) {
                Ok(text) => Some((text.chars().next().map_or(Key::Unknown, Key::Char), need)),
                Err(_) => Some((Key::Unknown, 1)),
            }
        }
        _ => Some((Key::Unknown, 1)),
    }
}

struct RawGuard {
    saved: libc::termios,
    hide_cursor: bool,
}

impl RawGuard {
    fn enter(hide_cursor: bool) -> io::Result<Self> {
        let mut saved = std::mem::MaybeUninit::<libc::termios>::uninit();
        // SAFETY: fd 0 is verified to be a terminal before entering RawGuard.
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, saved.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: tcgetattr succeeded and initialized `saved`.
        let saved = unsafe { saved.assume_init() };
        let mut raw = saved;
        raw.c_iflag &= !(libc::IXON | libc::ICRNL);
        raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN);
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        // SAFETY: `raw` is derived from valid termios attributes for fd 0.
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSADRAIN, &raw) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if hide_cursor {
            let mut out = io::stdout().lock();
            let _ = out.write_all(b"\x1b[?25l");
            let _ = out.flush();
        }
        Ok(Self { saved, hide_cursor })
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        // SAFETY: Restores the original termios saved from fd 0.
        unsafe {
            let _ = libc::tcsetattr(libc::STDIN_FILENO, libc::TCSADRAIN, &self.saved);
        }
        if self.hide_cursor {
            let mut out = io::stdout().lock();
            let _ = out.write_all(b"\x1b[?25h");
            let _ = out.flush();
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PollEvent {
    Key(Key),
    Resize,
    Interrupted,
}

pub(crate) trait Backend {
    fn width(&self) -> usize;
    fn height(&self) -> usize;
    fn color(&self) -> bool;
    fn ansi(&self) -> bool;
    fn glyphs(&self) -> &'static Glyphs;
    fn enter_prompt(&mut self) -> AppResult<()>;
    fn leave_prompt(&mut self);
    fn next_event(&mut self) -> AppResult<PollEvent>;
    fn write_raw(&mut self, text: &str) -> AppResult<()>;
}

pub(crate) struct TtyBackend {
    color: bool,
    ansi: bool,
    glyphs: &'static Glyphs,
    last_size: (usize, usize),
    pending: Vec<u8>,
    guard: Option<RawGuard>,
}

impl TtyBackend {
    pub fn new(term: Terminal) -> AppResult<Self> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err(Error::invalid(
                "Interactive setup requires a terminal. Run sudo foreman setup in an interactive shell",
            ));
        }
        let dumb = std::env::var_os("TERM").is_some_and(|v| v == "dumb");
        let size = Self::measure();
        Ok(Self {
            color: term.color && !dumb,
            ansi: !dumb,
            glyphs: Glyphs::detect(),
            last_size: size,
            pending: Vec::with_capacity(16),
            guard: None,
        })
    }

    fn measure() -> (usize, usize) {
        let width = terminal::width(io::stdout()).clamp(24, 4096);
        let height = terminal_size::terminal_size_of(io::stdout())
            .map(|(_, h)| usize::from(h.0))
            .filter(|&h| h > 0)
            .unwrap_or(24)
            .clamp(10, 512);
        (width, height)
    }

    fn poll_stdin(timeout_ms: libc::c_int) -> io::Result<bool> {
        let mut fd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: single initialized pollfd valid for the duration of poll.
        let rc = unsafe { libc::poll(&mut fd, 1, timeout_ms) };
        if rc > 0 {
            Ok(true)
        } else if rc == 0 {
            Ok(false)
        } else {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                Ok(false)
            } else {
                Err(err)
            }
        }
    }

    fn read_available(&mut self) -> io::Result<usize> {
        let mut chunk = [0u8; 32];
        match io::stdin().read(&mut chunk) {
            Ok(0) => Ok(0),
            Ok(n) => {
                self.pending.extend_from_slice(&chunk[..n]);
                Ok(n)
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => Ok(0),
            Err(err) => Err(err),
        }
    }
}

impl Backend for TtyBackend {
    fn width(&self) -> usize {
        self.last_size.0
    }

    fn height(&self) -> usize {
        self.last_size.1
    }

    fn color(&self) -> bool {
        self.color
    }

    fn ansi(&self) -> bool {
        self.ansi
    }

    fn glyphs(&self) -> &'static Glyphs {
        self.glyphs
    }

    fn enter_prompt(&mut self) -> AppResult<()> {
        self.last_size = Self::measure();
        if self.guard.is_none() {
            self.guard = Some(RawGuard::enter(self.ansi)?);
        }
        Ok(())
    }

    fn leave_prompt(&mut self) {
        self.guard = None;
    }

    fn next_event(&mut self) -> AppResult<PollEvent> {
        loop {
            if process::interrupted() {
                return Ok(PollEvent::Interrupted);
            }
            if !self.pending.is_empty() {
                if let Some((key, consumed)) = decode_key_bytes(&self.pending, false) {
                    self.pending.drain(..consumed);
                    return Ok(PollEvent::Key(key));
                }
                if Self::poll_stdin(25)? {
                    if self.read_available()? == 0 {
                        return Ok(PollEvent::Key(Key::CtrlD));
                    }
                    continue;
                }
                if let Some((key, consumed)) = decode_key_bytes(&self.pending, true) {
                    self.pending.drain(..consumed);
                    return Ok(PollEvent::Key(key));
                }
            }
            let current = Self::measure();
            if current != self.last_size {
                self.last_size = current;
                return Ok(PollEvent::Resize);
            }
            if Self::poll_stdin(100)? && self.read_available()? == 0 {
                return Ok(PollEvent::Key(Key::CtrlD));
            }
        }
    }

    fn write_raw(&mut self, text: &str) -> AppResult<()> {
        output(text);
        let _ = io::stdout().flush();
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SelectItem {
    pub label: String,
    pub hint: Option<String>,
}

impl SelectItem {
    pub fn new(label: impl Into<String>, hint: Option<impl Into<String>>) -> Self {
        Self {
            label: label.into(),
            hint: hint.map(Into::into),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct MultiSelectItem {
    pub label: String,
    pub hint: Option<String>,
    pub selected: bool,
}

impl MultiSelectItem {
    pub fn new(label: impl Into<String>, hint: Option<impl Into<String>>, selected: bool) -> Self {
        Self {
            label: label.into(),
            hint: hint.map(Into::into),
            selected,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct TextPrompt<'a> {
    pub prompt: &'a str,
    pub placeholder: &'a str,
    pub initial: &'a str,
    pub secret: bool,
    pub empty_summary: Option<&'a str>,
}

fn wrap_plain(text: &str, max_cols: usize) -> Vec<String> {
    let cleaned = clean(text);
    let limit = max_cols.max(8);
    if cleaned.is_empty() {
        return vec![String::new()];
    }
    let mut lines = Vec::new();
    let mut rest = cleaned.as_str();
    while !rest.is_empty() {
        let fit = fitting_bytes(rest, limit);
        let end = if fit >= rest.len() {
            rest.len()
        } else {
            rest[..fit].rfind(' ').filter(|&idx| idx > 0).unwrap_or(fit)
        };
        lines.push(rest[..end].to_owned());
        rest = rest[end..].trim_start();
    }
    lines
}

fn fitting_bytes(text: &str, max_cols: usize) -> usize {
    let mut used = 0usize;
    let mut first_end = 0usize;
    for (idx, g) in text.grapheme_indices(true) {
        let w = g.width();
        if idx == 0 {
            first_end = g.len();
        }
        if used + w > max_cols {
            return idx.max(first_end);
        }
        used += w;
    }
    text.len()
}

struct FrameBuilder {
    width: usize,
    color: bool,
    glyphs: &'static Glyphs,
    out: String,
    rows: usize,
}

impl FrameBuilder {
    fn new(width: usize, color: bool, glyphs: &'static Glyphs) -> Self {
        // Reserve 1 column so no terminal ever triggers right-margin autowrap.
        Self {
            width: width.saturating_sub(1).max(20),
            color,
            glyphs,
            out: String::new(),
            rows: 0,
        }
    }

    fn rail_prefix(&self, marker: &str, marker_tone: Tone) -> (String, usize) {
        let plain_w = marker.width() + 2;
        let styled = format!("{}  ", marker_tone.paint(marker, self.color));
        (styled, plain_w)
    }

    fn push_wrapped(&mut self, marker: &str, marker_tone: Tone, text: &str, text_tone: Tone) {
        let (first_prefix, prefix_w) = self.rail_prefix(marker, marker_tone);
        let (cont_prefix, _) = self.rail_prefix(self.glyphs.bar, Tone::Muted);
        let avail = self.width.saturating_sub(prefix_w).max(8);
        for (idx, segment) in wrap_plain(text, avail).into_iter().enumerate() {
            if idx == 0 {
                self.out.push_str(&first_prefix);
            } else {
                self.out.push_str(&cont_prefix);
            }
            self.out.push_str(&text_tone.paint(&segment, self.color));
            self.out.push('\n');
            self.rows += 1;
        }
    }

    fn push_terminal(&mut self, marker: &str, marker_tone: Tone, text: &str, text_tone: Tone) {
        let (first_prefix, prefix_w) = self.rail_prefix(marker, marker_tone);
        let cont_prefix = " ".repeat(prefix_w);
        let avail = self.width.saturating_sub(prefix_w).max(8);
        for (idx, segment) in wrap_plain(text, avail).into_iter().enumerate() {
            if idx == 0 {
                self.out.push_str(&first_prefix);
            } else {
                self.out.push_str(&cont_prefix);
            }
            self.out.push_str(&text_tone.paint(&segment, self.color));
            self.out.push('\n');
            self.rows += 1;
        }
    }

    fn push_footer(&mut self, hint: &str) {
        self.push_terminal(self.glyphs.bottom, Tone::Muted, hint, Tone::Muted);
    }

    fn push_bar(&mut self) {
        self.out
            .push_str(&Tone::Muted.paint(self.glyphs.bar, self.color));
        self.out.push('\n');
        self.rows += 1;
    }

    fn push_option(
        &mut self,
        bullet: &str,
        bullet_tone: Tone,
        label: &str,
        hint: Option<&str>,
        active: bool,
    ) {
        let (bar_prefix, bar_w) = self.rail_prefix(self.glyphs.bar, Tone::Muted);
        let bullet_w = bullet.width() + 1;
        let cont_pad = " ".repeat(bullet_w);
        let avail = self.width.saturating_sub(bar_w + bullet_w).max(8);
        let label_clean = clean(label);
        let hint_clean = hint.map(clean).filter(|h| !h.is_empty());

        let combined = match &hint_clean {
            Some(h) => format!("{label_clean}  ({h})"),
            None => label_clean.clone(),
        };
        if combined.width() <= avail {
            self.out.push_str(&bar_prefix);
            self.out.push_str(&bullet_tone.paint(bullet, self.color));
            self.out.push(' ');
            let label_tone = if active { Tone::Bold } else { Tone::Normal };
            self.out
                .push_str(&label_tone.paint(&label_clean, self.color));
            if let Some(h) = &hint_clean {
                self.out.push_str("  ");
                self.out
                    .push_str(&Tone::Muted.paint(&format!("({h})"), self.color));
            }
            self.out.push('\n');
            self.rows += 1;
            return;
        }

        let label_tone = if active { Tone::Bold } else { Tone::Normal };
        for (idx, seg) in wrap_plain(&label_clean, avail).into_iter().enumerate() {
            self.out.push_str(&bar_prefix);
            if idx == 0 {
                self.out.push_str(&bullet_tone.paint(bullet, self.color));
                self.out.push(' ');
            } else {
                self.out.push_str(&cont_pad);
            }
            self.out.push_str(&label_tone.paint(&seg, self.color));
            self.out.push('\n');
            self.rows += 1;
        }
        if let Some(h) = &hint_clean {
            for seg in wrap_plain(&format!("({h})"), avail) {
                self.out.push_str(&bar_prefix);
                self.out.push_str(&cont_pad);
                self.out.push_str(&Tone::Muted.paint(&seg, self.color));
                self.out.push('\n');
                self.rows += 1;
            }
        }
    }
}

fn viewport_bounds(total: usize, cursor: usize, term_height: usize) -> (usize, usize) {
    let cap = term_height.saturating_sub(8).clamp(4, 9);
    if total <= cap {
        return (0, total);
    }
    let half = cap / 2;
    let start = cursor.saturating_sub(half).min(total.saturating_sub(cap));
    (start, (start + cap).min(total))
}

#[derive(Clone, Debug)]
struct TextState {
    chars: Vec<char>,
    cursor: usize,
}

impl TextState {
    fn new(initial: &str) -> Self {
        let cleaned = clean(initial);
        let chars: Vec<char> = cleaned.chars().collect();
        let cursor = chars.len();
        Self { chars, cursor }
    }

    fn value(&self) -> String {
        self.chars.iter().collect()
    }

    fn apply(&mut self, key: Key) -> bool {
        match key {
            Key::Left if self.cursor > 0 => {
                self.cursor -= 1;
                false
            }
            Key::Right if self.cursor < self.chars.len() => {
                self.cursor += 1;
                false
            }
            Key::Home => {
                self.cursor = 0;
                false
            }
            Key::End => {
                self.cursor = self.chars.len();
                false
            }
            Key::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                self.chars.remove(self.cursor);
                true
            }
            Key::Delete if self.cursor < self.chars.len() => {
                self.chars.remove(self.cursor);
                true
            }
            Key::ClearLine if !self.chars.is_empty() => {
                self.chars.clear();
                self.cursor = 0;
                true
            }
            Key::Char(ch) if !ch.is_control() => {
                self.chars.insert(self.cursor, ch);
                self.cursor += 1;
                true
            }
            _ => false,
        }
    }

    fn render_line(
        &self,
        placeholder: &str,
        secret: bool,
        mask: char,
        max_cols: usize,
        color: bool,
    ) -> String {
        let avail = max_cols.saturating_sub(2).max(6);
        if self.chars.is_empty() {
            let ph = clean(placeholder);
            if ph.is_empty() {
                return if color {
                    "\x1b[7m \x1b[0m".to_owned()
                } else {
                    "_".to_owned()
                };
            }
            let fit = fitting_bytes(&ph, avail);
            let shown = &ph[..fit];
            if color {
                let mut iter = shown.graphemes(true);
                let first = iter.next().unwrap_or(" ");
                let rest = iter.as_str();
                return format!("\x1b[7m{first}\x1b[0m{}", Tone::Muted.paint(rest, true));
            }
            return format!("_{shown}");
        }

        let display: Vec<char> = if secret {
            vec![mask; self.chars.len()]
        } else {
            self.chars.clone()
        };
        // Keep cursor visible within a horizontal window of `avail` columns.
        let start = self.cursor.saturating_sub(avail.saturating_sub(2));
        let end = (start + avail).min(display.len());
        let before: String = display[start..self.cursor].iter().collect();
        if self.cursor < end {
            let at = display[self.cursor];
            let after: String = display[self.cursor + 1..end].iter().collect();
            if color {
                format!("{before}\x1b[7m{at}\x1b[0m{after}")
            } else {
                format!("{before}|{at}{after}")
            }
        } else if color {
            format!("{before}\x1b[7m \x1b[0m")
        } else {
            format!("{before}_")
        }
    }
}

pub(crate) struct Wizard<B: Backend> {
    backend: B,
}

impl Wizard<TtyBackend> {
    pub fn tty(term: Terminal) -> AppResult<Self> {
        Ok(Self {
            backend: TtyBackend::new(term)?,
        })
    }
}

impl<B: Backend> Wizard<B> {
    #[cfg(test)]
    pub fn with_backend(backend: B) -> Self {
        Self { backend }
    }

    #[cfg(test)]
    pub fn into_backend(self) -> B {
        self.backend
    }

    fn abort<T>(&mut self, prev_rows: usize, message: &str) -> AppResult<T> {
        self.backend.leave_prompt();
        let mut erase = String::new();
        if self.backend.ansi() && prev_rows > 0 {
            erase.push_str(&format!("\x1b[{prev_rows}A\r\x1b[J"));
        }
        let mut fb = FrameBuilder::new(
            self.backend.width(),
            self.backend.color(),
            self.backend.glyphs(),
        );
        fb.push_terminal(
            self.backend.glyphs().cancel,
            Tone::Bad,
            message,
            Tone::Caution,
        );
        erase.push_str(&fb.out);
        let _ = self.backend.write_raw(&erase);
        Err(Error::blocked(message))
    }

    fn redraw(&mut self, prev_rows: usize, frame: &FrameBuilder) -> AppResult<usize> {
        let mut buf = String::with_capacity(frame.out.len() + 24);
        if self.backend.ansi() && prev_rows > 0 {
            buf.push_str(&format!("\x1b[{prev_rows}A\r\x1b[J"));
        }
        buf.push_str(&frame.out);
        self.backend.write_raw(&buf)?;
        Ok(frame.rows)
    }

    fn collapse(&mut self, prev_rows: usize, prompt: &str, summary: &str) -> AppResult<()> {
        self.backend.leave_prompt();
        let mut fb = FrameBuilder::new(
            self.backend.width(),
            self.backend.color(),
            self.backend.glyphs(),
        );
        fb.push_wrapped(self.backend.glyphs().done, Tone::Good, prompt, Tone::Bold);
        fb.push_wrapped(self.backend.glyphs().bar, Tone::Muted, summary, Tone::Muted);
        fb.push_bar();
        let mut buf = String::with_capacity(fb.out.len() + 24);
        if self.backend.ansi() && prev_rows > 0 {
            buf.push_str(&format!("\x1b[{prev_rows}A\r\x1b[J"));
        }
        buf.push_str(&fb.out);
        self.backend.write_raw(&buf)
    }

    pub fn intro(&mut self, title: &str) -> AppResult<()> {
        let mut fb = FrameBuilder::new(
            self.backend.width(),
            self.backend.color(),
            self.backend.glyphs(),
        );
        fb.out.push('\n');
        fb.push_wrapped(self.backend.glyphs().top, Tone::Info, title, Tone::Bold);
        fb.push_bar();
        self.backend.write_raw(&fb.out)
    }

    pub fn note(&mut self, title: &str, lines: &[String]) -> AppResult<()> {
        let mut fb = FrameBuilder::new(
            self.backend.width(),
            self.backend.color(),
            self.backend.glyphs(),
        );
        fb.push_wrapped(self.backend.glyphs().done, Tone::Info, title, Tone::Bold);
        for line in lines {
            fb.push_wrapped(self.backend.glyphs().bar, Tone::Muted, line, Tone::Normal);
        }
        fb.push_bar();
        self.backend.write_raw(&fb.out)
    }

    pub fn step_ok(&mut self, message: &str) -> AppResult<()> {
        let mut fb = FrameBuilder::new(
            self.backend.width(),
            self.backend.color(),
            self.backend.glyphs(),
        );
        fb.push_wrapped(self.backend.glyphs().ok, Tone::Good, message, Tone::Normal);
        fb.push_bar();
        self.backend.write_raw(&fb.out)
    }

    pub fn step_warn(&mut self, message: &str) -> AppResult<()> {
        let mut fb = FrameBuilder::new(
            self.backend.width(),
            self.backend.color(),
            self.backend.glyphs(),
        );
        fb.push_wrapped(
            self.backend.glyphs().warn,
            Tone::Caution,
            message,
            Tone::Caution,
        );
        fb.push_bar();
        self.backend.write_raw(&fb.out)
    }

    pub fn outro(&mut self, title: &str, next_steps: &[String]) -> AppResult<()> {
        let mut fb = FrameBuilder::new(
            self.backend.width(),
            self.backend.color(),
            self.backend.glyphs(),
        );
        fb.push_terminal(self.backend.glyphs().bottom, Tone::Good, title, Tone::Bold);
        let mut out = fb.out;
        if !next_steps.is_empty() {
            out.push('\n');
            out.push_str(&Tone::Bold.paint("Next steps", self.backend.color()));
            out.push('\n');
            for cmd in next_steps {
                out.push_str("  ");
                out.push_str(&Tone::Info.paint(&clean(cmd), self.backend.color()));
                out.push('\n');
            }
        }
        self.backend.write_raw(&out)
    }

    pub fn select(
        &mut self,
        prompt: &str,
        items: &[SelectItem],
        default_idx: usize,
    ) -> AppResult<usize> {
        if items.is_empty() {
            return Err(Error::invalid("No options available for selection"));
        }
        let mut idx = default_idx.min(items.len() - 1);
        if !self.backend.ansi() {
            return self.select_dumb(prompt, items, idx);
        }
        self.backend.enter_prompt()?;
        let mut prev_rows = 0usize;
        loop {
            let glyphs = self.backend.glyphs();
            let mut fb = FrameBuilder::new(self.backend.width(), self.backend.color(), glyphs);
            fb.push_wrapped(glyphs.active, Tone::Info, prompt, Tone::Bold);
            let (start, end) = viewport_bounds(items.len(), idx, self.backend.height());
            if start > 0 {
                fb.push_wrapped(
                    glyphs.bar,
                    Tone::Muted,
                    &format!("... {start} above"),
                    Tone::Muted,
                );
            }
            for (i, item) in items.iter().enumerate().take(end).skip(start) {
                let active = i == idx;
                let (bullet, tone) = if active {
                    (glyphs.radio_on, Tone::Good)
                } else {
                    (glyphs.radio_off, Tone::Muted)
                };
                fb.push_option(bullet, tone, &item.label, item.hint.as_deref(), active);
            }
            if end < items.len() {
                fb.push_wrapped(
                    glyphs.bar,
                    Tone::Muted,
                    &format!("... {} more", items.len() - end),
                    Tone::Muted,
                );
            }
            let d = glyphs.dot;
            fb.push_footer(&format!("Up/Down move {d} Enter select {d} Esc cancel"));
            prev_rows = self.redraw(prev_rows, &fb)?;

            match self.backend.next_event()? {
                PollEvent::Resize => continue,
                PollEvent::Interrupted | PollEvent::Key(Key::Esc | Key::CtrlC | Key::CtrlD) => {
                    return self.abort(prev_rows, "Setup cancelled");
                }
                PollEvent::Key(Key::Up | Key::Char('k')) => {
                    idx = if idx == 0 { items.len() - 1 } else { idx - 1 };
                }
                PollEvent::Key(Key::Down | Key::Tab | Key::Char('j')) => {
                    idx = (idx + 1) % items.len();
                }
                PollEvent::Key(Key::Home) => idx = 0,
                PollEvent::Key(Key::End) => idx = items.len() - 1,
                PollEvent::Key(Key::Enter) => {
                    self.collapse(prev_rows, prompt, &items[idx].label)?;
                    return Ok(idx);
                }
                PollEvent::Key(_) => {}
            }
        }
    }

    pub fn multi_select(
        &mut self,
        prompt: &str,
        items: &[MultiSelectItem],
        required: bool,
    ) -> AppResult<Vec<usize>> {
        if items.is_empty() {
            return Ok(vec![]);
        }
        let mut checked: Vec<bool> = items.iter().map(|i| i.selected).collect();
        let mut idx = 0usize;
        let mut warning: Option<&'static str> = None;
        if !self.backend.ansi() {
            return self.multi_select_dumb(prompt, items, &mut checked, required);
        }
        self.backend.enter_prompt()?;
        let mut prev_rows = 0usize;
        loop {
            let glyphs = self.backend.glyphs();
            let mut fb = FrameBuilder::new(self.backend.width(), self.backend.color(), glyphs);
            let (head, head_tone) = if warning.is_some() {
                (glyphs.warn, Tone::Caution)
            } else {
                (glyphs.active, Tone::Info)
            };
            fb.push_wrapped(head, head_tone, prompt, Tone::Bold);
            let (start, end) = viewport_bounds(items.len(), idx, self.backend.height());
            if start > 0 {
                fb.push_wrapped(
                    glyphs.bar,
                    Tone::Muted,
                    &format!("... {start} above"),
                    Tone::Muted,
                );
            }
            for (i, item) in items.iter().enumerate().take(end).skip(start) {
                let active = i == idx;
                let (bullet, tone) = if checked[i] {
                    (glyphs.check_on, Tone::Good)
                } else {
                    (glyphs.check_off, Tone::Muted)
                };
                fb.push_option(bullet, tone, &item.label, item.hint.as_deref(), active);
            }
            if end < items.len() {
                fb.push_wrapped(
                    glyphs.bar,
                    Tone::Muted,
                    &format!("... {} more", items.len() - end),
                    Tone::Muted,
                );
            }
            if let Some(msg) = warning {
                fb.push_wrapped(glyphs.bar, Tone::Muted, msg, Tone::Caution);
            }
            let d = glyphs.dot;
            fb.push_footer(&format!(
                "Up/Down move {d} Space toggle {d} a all {d} Enter confirm {d} Esc cancel"
            ));
            prev_rows = self.redraw(prev_rows, &fb)?;

            match self.backend.next_event()? {
                PollEvent::Resize => continue,
                PollEvent::Interrupted | PollEvent::Key(Key::Esc | Key::CtrlC | Key::CtrlD) => {
                    return self.abort(prev_rows, "Setup cancelled");
                }
                PollEvent::Key(Key::Up | Key::Char('k')) => {
                    idx = if idx == 0 { items.len() - 1 } else { idx - 1 };
                }
                PollEvent::Key(Key::Down | Key::Tab | Key::Char('j')) => {
                    idx = (idx + 1) % items.len();
                }
                PollEvent::Key(Key::Char(' ')) => {
                    checked[idx] = !checked[idx];
                    warning = None;
                }
                PollEvent::Key(Key::Char('a')) => {
                    let next = !checked.iter().all(|&c| c);
                    checked.fill(next);
                    warning = None;
                }
                PollEvent::Key(Key::Enter) => {
                    let selected: Vec<usize> = checked
                        .iter()
                        .enumerate()
                        .filter_map(|(i, &on)| on.then_some(i))
                        .collect();
                    if required && selected.is_empty() {
                        warning = Some("Select at least one option with Space");
                        continue;
                    }
                    let summary = if selected.is_empty() {
                        "None".to_owned()
                    } else {
                        selected
                            .iter()
                            .map(|&i| items[i].label.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    };
                    self.collapse(prev_rows, prompt, &summary)?;
                    return Ok(selected);
                }
                PollEvent::Key(_) => {}
            }
        }
    }

    pub fn confirm(&mut self, prompt: &str, default: bool) -> AppResult<bool> {
        let mut value = default;
        if !self.backend.ansi() {
            return self.confirm_dumb(prompt, default);
        }
        self.backend.enter_prompt()?;
        let mut prev_rows = 0usize;
        loop {
            let glyphs = self.backend.glyphs();
            let mut fb = FrameBuilder::new(self.backend.width(), self.backend.color(), glyphs);
            fb.push_wrapped(glyphs.active, Tone::Info, prompt, Tone::Bold);
            let (bar_prefix, _) = fb.rail_prefix(glyphs.bar, Tone::Muted);
            let yes = if value {
                format!(
                    "{} {}",
                    Tone::Good.paint(glyphs.radio_on, self.backend.color()),
                    Tone::Bold.paint("Yes", self.backend.color())
                )
            } else {
                format!(
                    "{} {}",
                    Tone::Muted.paint(glyphs.radio_off, self.backend.color()),
                    Tone::Muted.paint("Yes", self.backend.color())
                )
            };
            let no = if !value {
                format!(
                    "{} {}",
                    Tone::Good.paint(glyphs.radio_on, self.backend.color()),
                    Tone::Bold.paint("No", self.backend.color())
                )
            } else {
                format!(
                    "{} {}",
                    Tone::Muted.paint(glyphs.radio_off, self.backend.color()),
                    Tone::Muted.paint("No", self.backend.color())
                )
            };
            fb.out.push_str(&bar_prefix);
            fb.out.push_str(&yes);
            fb.out.push_str("   ");
            fb.out.push_str(&no);
            fb.out.push('\n');
            fb.rows += 1;
            let d = glyphs.dot;
            fb.push_footer(&format!(
                "Left/Right toggle {d} y/n {d} Enter confirm {d} Esc cancel"
            ));
            prev_rows = self.redraw(prev_rows, &fb)?;

            match self.backend.next_event()? {
                PollEvent::Resize => continue,
                PollEvent::Interrupted | PollEvent::Key(Key::Esc | Key::CtrlC | Key::CtrlD) => {
                    return self.abort(prev_rows, "Setup cancelled");
                }
                PollEvent::Key(
                    Key::Left | Key::Right | Key::Up | Key::Down | Key::Tab | Key::Char(' '),
                ) => {
                    value = !value;
                }
                PollEvent::Key(Key::Char('y' | 'Y')) => value = true,
                PollEvent::Key(Key::Char('n' | 'N')) => value = false,
                PollEvent::Key(Key::Enter) => {
                    self.collapse(prev_rows, prompt, if value { "Yes" } else { "No" })?;
                    return Ok(value);
                }
                PollEvent::Key(_) => {}
            }
        }
    }

    pub fn text<F>(&mut self, spec: TextPrompt<'_>, mut validate: F) -> AppResult<String>
    where
        F: FnMut(&str) -> Result<(), String>,
    {
        let mut state = TextState::new(if spec.secret { "" } else { spec.initial });
        let mut error: Option<String> = None;
        if !self.backend.ansi() {
            return self.text_dumb(spec, validate);
        }
        self.backend.enter_prompt()?;
        let mut prev_rows = 0usize;
        loop {
            let glyphs = self.backend.glyphs();
            let mut fb = FrameBuilder::new(self.backend.width(), self.backend.color(), glyphs);
            let (head, head_tone) = if error.is_some() {
                (glyphs.warn, Tone::Caution)
            } else {
                (glyphs.active, Tone::Info)
            };
            fb.push_wrapped(head, head_tone, spec.prompt, Tone::Bold);

            let (bar_prefix, bar_w) = fb.rail_prefix(glyphs.bar, Tone::Muted);
            let avail = fb.width.saturating_sub(bar_w).max(8);
            let rendered_input = state.render_line(
                spec.placeholder,
                spec.secret,
                glyphs.mask,
                avail,
                self.backend.color(),
            );
            fb.out.push_str(&bar_prefix);
            fb.out.push_str(&rendered_input);
            fb.out.push('\n');
            fb.rows += 1;

            if let Some(msg) = &error {
                fb.push_wrapped(glyphs.bar, Tone::Muted, msg, Tone::Caution);
            }
            let d = glyphs.dot;
            fb.push_footer(&format!("Enter submit {d} Ctrl+U clear {d} Esc cancel"));
            prev_rows = self.redraw(prev_rows, &fb)?;

            match self.backend.next_event()? {
                PollEvent::Resize => continue,
                PollEvent::Interrupted | PollEvent::Key(Key::Esc | Key::CtrlC | Key::CtrlD) => {
                    return self.abort(prev_rows, "Setup cancelled");
                }
                PollEvent::Key(Key::Enter) => {
                    let raw = state.value();
                    let candidate = raw.trim();
                    match validate(candidate) {
                        Ok(()) => {
                            let summary = if candidate.is_empty() {
                                spec.empty_summary.unwrap_or("None").to_owned()
                            } else if spec.secret {
                                let mask_run: String =
                                    std::iter::repeat_n(glyphs.mask, 8).collect();
                                format!("{mask_run} (hidden)")
                            } else {
                                candidate.to_owned()
                            };
                            self.collapse(prev_rows, spec.prompt, &summary)?;
                            return Ok(candidate.to_owned());
                        }
                        Err(reason) => {
                            error = Some(reason);
                        }
                    }
                }
                PollEvent::Key(key) => {
                    if state.apply(key) {
                        error = None;
                    }
                }
            }
        }
    }

    fn read_dumb_line(&mut self) -> AppResult<String> {
        self.backend.enter_prompt()?;
        let mut state = TextState::new("");
        loop {
            match self.backend.next_event()? {
                PollEvent::Resize => continue,
                PollEvent::Interrupted | PollEvent::Key(Key::Esc | Key::CtrlC | Key::CtrlD) => {
                    return self.abort(0, "Setup cancelled");
                }
                PollEvent::Key(Key::Enter) => {
                    self.backend.leave_prompt();
                    self.backend.write_raw("\n")?;
                    return Ok(state.value());
                }
                PollEvent::Key(key) => {
                    let _ = state.apply(key);
                }
            }
        }
    }

    fn select_dumb(
        &mut self,
        prompt: &str,
        items: &[SelectItem],
        default_idx: usize,
    ) -> AppResult<usize> {
        let glyphs = self.backend.glyphs();
        let mut fb = FrameBuilder::new(self.backend.width(), false, glyphs);
        fb.push_wrapped(glyphs.active, Tone::Normal, prompt, Tone::Normal);
        for (i, item) in items.iter().enumerate() {
            let label = match &item.hint {
                Some(h) => format!("{}) {} ({h})", i + 1, item.label),
                None => format!("{}) {}", i + 1, item.label),
            };
            fb.push_wrapped(glyphs.bar, Tone::Normal, &label, Tone::Normal);
        }
        fb.push_footer(&format!("Choose 1-{} [{}]:", items.len(), default_idx + 1));
        self.backend.write_raw(&fb.out)?;
        loop {
            let answer = self.read_dumb_line()?;
            let trimmed = answer.trim();
            if trimmed.is_empty() {
                self.collapse(0, prompt, &items[default_idx].label)?;
                return Ok(default_idx);
            }
            if let Ok(n) = trimmed.parse::<usize>()
                && (1..=items.len()).contains(&n)
            {
                self.collapse(0, prompt, &items[n - 1].label)?;
                return Ok(n - 1);
            }
            self.step_warn(&format!("Enter a number between 1 and {}", items.len()))?;
        }
    }

    fn multi_select_dumb(
        &mut self,
        prompt: &str,
        items: &[MultiSelectItem],
        checked: &mut [bool],
        required: bool,
    ) -> AppResult<Vec<usize>> {
        let glyphs = self.backend.glyphs();
        let defaults: Vec<String> = checked
            .iter()
            .enumerate()
            .filter(|&(_, &on)| on)
            .map(|(i, _)| (i + 1).to_string())
            .collect();
        let default_label = if defaults.is_empty() {
            "none".to_owned()
        } else {
            defaults.join(",")
        };
        let mut fb = FrameBuilder::new(self.backend.width(), false, glyphs);
        fb.push_wrapped(glyphs.active, Tone::Normal, prompt, Tone::Normal);
        for (i, item) in items.iter().enumerate() {
            let mark = if checked[i] { "[x]" } else { "[ ]" };
            fb.push_wrapped(
                glyphs.bar,
                Tone::Normal,
                &format!("{}) {mark} {}", i + 1, item.label),
                Tone::Normal,
            );
        }
        fb.push_footer(&format!(
            "Comma-separated numbers, 'all', or 'none' [{default_label}]:"
        ));
        self.backend.write_raw(&fb.out)?;
        loop {
            let answer = self.read_dumb_line()?;
            let trimmed = answer.trim();
            let chosen: Option<Vec<usize>> = if trimmed.is_empty() {
                Some(
                    checked
                        .iter()
                        .enumerate()
                        .filter_map(|(i, &on)| on.then_some(i))
                        .collect(),
                )
            } else if trimmed.eq_ignore_ascii_case("none") {
                Some(vec![])
            } else if trimmed.eq_ignore_ascii_case("all") {
                Some((0..items.len()).collect())
            } else {
                let mut parsed = Vec::new();
                let mut ok = true;
                for token in trimmed.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                    match token.parse::<usize>() {
                        Ok(n) if (1..=items.len()).contains(&n) => {
                            if !parsed.contains(&(n - 1)) {
                                parsed.push(n - 1);
                            }
                        }
                        _ => {
                            ok = false;
                            break;
                        }
                    }
                }
                ok.then_some(parsed)
            };
            let Some(selected) = chosen else {
                self.step_warn("Enter comma-separated option numbers, 'all', or 'none'")?;
                continue;
            };
            if required && selected.is_empty() {
                self.step_warn("Select at least one option")?;
                continue;
            }
            let summary = if selected.is_empty() {
                "None".to_owned()
            } else {
                selected
                    .iter()
                    .map(|&i| items[i].label.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            self.collapse(0, prompt, &summary)?;
            return Ok(selected);
        }
    }

    fn confirm_dumb(&mut self, prompt: &str, default: bool) -> AppResult<bool> {
        let glyphs = self.backend.glyphs();
        let mut fb = FrameBuilder::new(self.backend.width(), false, glyphs);
        fb.push_wrapped(
            glyphs.active,
            Tone::Normal,
            &format!("{prompt} {}", if default { "[Y/n]" } else { "[y/N]" }),
            Tone::Normal,
        );
        self.backend.write_raw(&fb.out)?;
        loop {
            let answer = self.read_dumb_line()?;
            match answer.trim().to_ascii_lowercase().as_str() {
                "" => {
                    self.collapse(0, prompt, if default { "Yes" } else { "No" })?;
                    return Ok(default);
                }
                "y" | "yes" => {
                    self.collapse(0, prompt, "Yes")?;
                    return Ok(true);
                }
                "n" | "no" => {
                    self.collapse(0, prompt, "No")?;
                    return Ok(false);
                }
                _ => self.step_warn("Answer y or n")?,
            }
        }
    }

    fn text_dumb<F>(&mut self, spec: TextPrompt<'_>, mut validate: F) -> AppResult<String>
    where
        F: FnMut(&str) -> Result<(), String>,
    {
        let glyphs = self.backend.glyphs();
        let mut fb = FrameBuilder::new(self.backend.width(), false, glyphs);
        fb.push_wrapped(glyphs.active, Tone::Normal, spec.prompt, Tone::Normal);
        if !spec.placeholder.is_empty() {
            fb.push_footer(spec.placeholder);
        }
        self.backend.write_raw(&fb.out)?;
        loop {
            let raw = self.read_dumb_line()?;
            let trimmed = raw.trim();
            let effective = if trimmed.is_empty() && !spec.secret && !spec.initial.is_empty() {
                spec.initial
            } else {
                trimmed
            };
            match validate(effective) {
                Ok(()) => {
                    let summary = if effective.is_empty() {
                        spec.empty_summary.unwrap_or("None").to_owned()
                    } else if spec.secret {
                        let mask_run: String = std::iter::repeat_n(glyphs.mask, 8).collect();
                        format!("{mask_run} (hidden)")
                    } else {
                        effective.to_owned()
                    };
                    self.collapse(0, spec.prompt, &summary)?;
                    return Ok(effective.to_owned());
                }
                Err(reason) => self.step_warn(&reason)?,
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::collections::VecDeque;

    pub(crate) struct ScriptBackend {
        pub width: usize,
        pub height: usize,
        pub color: bool,
        pub ansi: bool,
        pub glyphs: &'static Glyphs,
        pub events: VecDeque<PollEvent>,
        pub output: String,
    }

    impl ScriptBackend {
        pub fn new(
            width: usize,
            color: bool,
            ansi: bool,
            glyphs: &'static Glyphs,
            keys: impl IntoIterator<Item = Key>,
        ) -> Self {
            Self {
                width,
                height: 24,
                color,
                ansi,
                glyphs,
                events: keys.into_iter().map(PollEvent::Key).collect(),
                output: String::new(),
            }
        }
    }

    impl Backend for ScriptBackend {
        fn width(&self) -> usize {
            self.width
        }

        fn height(&self) -> usize {
            self.height
        }

        fn color(&self) -> bool {
            self.color
        }

        fn ansi(&self) -> bool {
            self.ansi
        }

        fn glyphs(&self) -> &'static Glyphs {
            self.glyphs
        }

        fn enter_prompt(&mut self) -> AppResult<()> {
            Ok(())
        }

        fn leave_prompt(&mut self) {}

        fn next_event(&mut self) -> AppResult<PollEvent> {
            Ok(self
                .events
                .pop_front()
                .unwrap_or(PollEvent::Key(Key::CtrlD)))
        }

        fn write_raw(&mut self, text: &str) -> AppResult<()> {
            self.output.push_str(text);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::ScriptBackend;
    use super::*;

    #[test]
    fn decodes_csi_ss3_utf8_and_standalone_escape() {
        assert_eq!(decode_key_bytes(b"\x1b[A", false), Some((Key::Up, 3)));
        assert_eq!(decode_key_bytes(b"\x1bOB", false), Some((Key::Down, 3)));
        assert_eq!(decode_key_bytes(b"\x1b[1;5C", false), Some((Key::Right, 6)));
        assert_eq!(decode_key_bytes(b"\x1b[3~", false), Some((Key::Delete, 4)));
        assert_eq!(decode_key_bytes(b"\x1b", false), None);
        assert_eq!(decode_key_bytes(b"\x1b", true), Some((Key::Esc, 1)));
        assert_eq!(decode_key_bytes(b"\x03", false), Some((Key::CtrlC, 1)));
        assert_eq!(decode_key_bytes(b"\x15", false), Some((Key::ClearLine, 1)));
        assert_eq!(
            decode_key_bytes("é".as_bytes(), false),
            Some((Key::Char('é'), 2))
        );
    }

    #[test]
    fn glyphs_fall_back_to_ascii_on_dumb_term_or_c_locale() {
        assert_eq!(
            Glyphs::from_env(Some("dumb"), Some("en_GB.UTF-8")),
            &Glyphs::ASCII
        );
        assert_eq!(
            Glyphs::from_env(Some("xterm-256color"), Some("C")),
            &Glyphs::ASCII
        );
        assert_eq!(
            Glyphs::from_env(Some("xterm-256color"), Some("C.UTF-8")),
            &Glyphs::UTF8
        );
        assert_eq!(
            Glyphs::from_env(Some("xterm-256color"), None),
            &Glyphs::UTF8
        );
    }

    #[test]
    fn secret_input_never_leaks_plaintext_or_length_to_output() {
        let secret = "https://hooks.example.com/super-secret-webhook-token-98765";
        let mut keys: Vec<Key> = "http://bad.example"
            .chars()
            .map(Key::Char)
            .chain([Key::Enter, Key::ClearLine])
            .chain(secret.chars().map(Key::Char))
            .chain([Key::Enter])
            .collect();
        let backend = ScriptBackend::new(80, true, true, &Glyphs::UTF8, keys.drain(..));
        let mut wiz = Wizard::with_backend(backend);
        let value = wiz
            .text(
                TextPrompt {
                    prompt: "Webhook HTTPS URL",
                    placeholder: "https://...",
                    initial: "",
                    secret: true,
                    empty_summary: None,
                },
                |v| {
                    if v.starts_with("https://") {
                        Ok(())
                    } else {
                        Err("Must start with https://".into())
                    }
                },
            )
            .unwrap();
        assert_eq!(value, secret);
        let rendered = wiz.into_backend().output;
        assert!(rendered.contains("Must start with https://"));
        assert!(!rendered.contains("hooks.example.com"));
        assert!(!rendered.contains("super-secret"));
        assert!(!rendered.contains("bad.example"));
        assert!(rendered.contains("•••••••• (hidden)"));
    }

    #[test]
    fn select_multiselect_and_confirm_work_across_widths_and_ascii_mode() {
        for (width, color, ansi, glyphs) in [
            (40, false, true, &Glyphs::UTF8),
            (60, true, true, &Glyphs::UTF8),
            (80, false, true, &Glyphs::ASCII),
            (120, true, true, &Glyphs::UTF8),
        ] {
            let keys = [
                Key::Down,
                Key::Enter,
                Key::Down,
                Key::Char(' '),
                Key::Enter,
                Key::Left,
                Key::Enter,
            ];
            let mut wiz =
                Wizard::with_backend(ScriptBackend::new(width, color, ansi, glyphs, keys));
            wiz.intro("Foreman setup · v0.7.0").unwrap();
            let sel = wiz
                .select(
                    "Reboot policy for unattended maintenance",
                    &[
                        SelectItem::new("Automatic within window", Some("recommended")),
                        SelectItem::new("Never reboot automatically", Some("record pending state")),
                    ],
                    0,
                )
                .unwrap();
            assert_eq!(sel, 1);

            let multi = wiz
                .multi_select(
                    "Services to verify after reboot",
                    &[
                        MultiSelectItem::new("ssh", Some("enabled"), true),
                        MultiSelectItem::new("wg-quick@wg0", Some("enabled"), false),
                    ],
                    true,
                )
                .unwrap();
            assert_eq!(multi, vec![0, 1]);

            let ok = wiz.confirm("Apply this configuration?", false).unwrap();
            assert!(ok);
            wiz.outro("Setup complete", &["foreman status".into()])
                .unwrap();

            let out = wiz.into_backend().output;
            if !color {
                assert!(
                    !out.contains("\x1b[0m"),
                    "unexpected SGR colour in monochrome output"
                );
            }
            if glyphs == &Glyphs::ASCII {
                let intro_clean = out.replace("·", "-");
                assert!(
                    intro_clean.is_ascii(),
                    "expected pure ASCII glyphs: {out:?}"
                );
            }
        }
    }

    #[test]
    fn dumb_terminal_mode_emits_zero_ansi_escapes() {
        let keys: Vec<Key> = "2\n1,2\ny\n"
            .chars()
            .map(|c| if c == '\n' { Key::Enter } else { Key::Char(c) })
            .collect();
        let mut wiz =
            Wizard::with_backend(ScriptBackend::new(60, false, false, &Glyphs::ASCII, keys));
        wiz.intro("Foreman setup").unwrap();
        let sel = wiz
            .select(
                "Reboot policy",
                &[
                    SelectItem::new("Auto", None::<&str>),
                    SelectItem::new("Never", None::<&str>),
                ],
                0,
            )
            .unwrap();
        assert_eq!(sel, 1);
        let multi = wiz
            .multi_select(
                "Services",
                &[
                    MultiSelectItem::new("ssh", None::<&str>, true),
                    MultiSelectItem::new("tailscaled", None::<&str>, false),
                ],
                true,
            )
            .unwrap();
        assert_eq!(multi, vec![0, 1]);
        assert!(wiz.confirm("Apply?", false).unwrap());
        let out = wiz.into_backend().output;
        assert!(
            !out.contains('\x1b'),
            "dumb terminal output contained ESC: {out:?}"
        );
        assert!(
            out.is_ascii(),
            "dumb terminal output was not pure ASCII: {out:?}"
        );
    }

    #[test]
    fn escape_and_ctrl_c_cancel_with_blocked_outcome() {
        for cancel_key in [Key::Esc, Key::CtrlC] {
            let mut wiz = Wizard::with_backend(ScriptBackend::new(
                80,
                false,
                true,
                &Glyphs::UTF8,
                [cancel_key],
            ));
            let err = wiz.confirm("Apply?", true).unwrap_err();
            assert_eq!(err.outcome, crate::Outcome::Blocked);
        }
    }
}
