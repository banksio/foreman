use super::{Terminal, Tone, output};
use std::fmt::Display;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub fn literal(text: &str) -> String {
    text.chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(*c,
        '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}')
        })
        .collect()
}

pub fn clean(text: &str) -> String {
    literal(&text.replace(['\n', '\t', '\r'], " "))
}

fn fitting_prefix(text: &str, width: usize) -> usize {
    let mut used = 0;
    for (i, g) in text.grapheme_indices(true) {
        used += g.width();
        if used > width {
            return i;
        }
    }
    text.len()
}

pub fn middle(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.into();
    }
    if width == 0 {
        return String::new();
    }
    let left = fitting_prefix(text, (width - 1) / 2);
    let mut remaining = width - 1 - text[..left].width();
    let mut right = text.len();
    for (i, g) in text.grapheme_indices(true).rev() {
        if g.width() > remaining {
            break;
        }
        remaining -= g.width();
        right = i;
    }
    format!("{}…{}", &text[..left], &text[right..])
}

pub struct Cell {
    text: String,
    tone: Tone,
    path: bool,
    numeric: bool,
}

impl Cell {
    pub fn new(value: impl Display, tone: Tone) -> Self {
        Self {
            text: clean(&value.to_string()),
            tone,
            path: false,
            numeric: false,
        }
    }
    pub fn path(value: impl Display) -> Self {
        Self {
            path: true,
            ..Self::new(value, Tone::Muted)
        }
    }
    pub fn number(value: impl Display, tone: Tone) -> Self {
        Self {
            numeric: true,
            ..Self::new(value, tone)
        }
    }
}

pub struct View {
    pub(super) term: Terminal,
    pub(super) text: String,
}

impl View {
    pub fn new(term: Terminal) -> Self {
        Self {
            term,
            text: String::new(),
        }
    }
    pub fn send(self) {
        output(&self.text)
    }
    pub fn space(&mut self) {
        if !self.text.is_empty() && !self.text.ends_with("\n\n") {
            self.text.push('\n')
        }
    }
    pub fn heading(&mut self, label: &str) {
        self.space();
        self.line(label, Tone::Bold);
    }
    pub fn line(&mut self, value: impl Display, tone: Tone) {
        self.wrapped("", &clean(&value.to_string()), tone);
    }
    pub fn field(&mut self, label: &str, value: impl Display, tone: Tone) {
        let prefix = format!("{:16} ", clean(label));
        self.wrapped(&prefix, &clean(&value.to_string()), tone);
    }
    fn wrapped(&mut self, prefix: &str, text: &str, tone: Tone) {
        let indent = prefix.width();
        let width = self.term.width;
        let mut rest = text;
        let compact = width < indent + 16 && indent != 0;
        if compact {
            self.line(prefix.trim_end(), Tone::Bold)
        }
        let mut first = true;
        loop {
            let pad = if compact { 0 } else { indent };
            if first && !compact {
                self.text.push_str(prefix)
            } else {
                self.text.push_str(&" ".repeat(pad))
            }
            let n = prefix_len(rest, width - pad);
            let end = if n == rest.len() {
                rest.len()
            } else {
                rest[..n].rfind(' ').filter(|i| *i > 0).unwrap_or(n)
            };
            self.text
                .push_str(&tone.paint(&rest[..end], self.term.color));
            self.text.push('\n');
            rest = rest[end..].trim_start();
            if rest.is_empty() {
                break;
            }
            first = false;
        }
        fn prefix_len(s: &str, w: usize) -> usize {
            fitting_prefix(s, w).max(s.graphemes(true).next().map_or(0, str::len))
        }
    }
    /// Keep copyable commands and full paths intact even on narrow screens.
    pub fn exact(&mut self, text: &str) {
        self.text
            .push_str(&Tone::Info.paint(&clean(text), self.term.color));
        self.text.push('\n');
    }
    pub fn table(&mut self, headers: &[&str], rows: Vec<Vec<Cell>>) {
        if rows.is_empty() {
            return;
        }
        let mut sizes: Vec<_> = headers.iter().map(|s| s.width()).collect();
        let mut flexible = None;
        for row in &rows {
            assert_eq!(row.len(), sizes.len());
            for (i, c) in row.iter().enumerate() {
                sizes[i] = sizes[i].max(c.text.width());
                if c.path && !self.term.full {
                    flexible = Some(i)
                }
            }
        }
        // One very long ID should not collapse an entire inventory into cards.
        let gaps = 2 * (headers.len() - 1);
        let mut id_limit = usize::MAX;
        if !rows[0][0].path && self.term.width >= 50 {
            let fixed = sizes
                .iter()
                .enumerate()
                .skip(1)
                .map(|(i, n)| {
                    if Some(i) == flexible {
                        headers[i].width().max(8)
                    } else {
                        *n
                    }
                })
                .sum::<usize>()
                + gaps;
            id_limit = self
                .term
                .width
                .saturating_sub(fixed)
                .max(headers[0].width());
            sizes[0] = rows
                .iter()
                .map(|r| r[0].text.width())
                .filter(|n| *n <= id_limit)
                .max()
                .unwrap_or(0)
                .max(headers[0].width());
        }
        let total = sizes.iter().sum::<usize>() + gaps;
        if let Some(i) = flexible {
            sizes[i] = sizes[i]
                .saturating_sub(total.saturating_sub(self.term.width))
                .max(headers[i].width().max(8));
        }
        let fallback = self.term.width < 50
            || sizes.iter().sum::<usize>() + 2 * (headers.len() - 1) > self.term.width;
        if fallback {
            for row in rows {
                self.space();
                for (h, c) in headers.iter().zip(row) {
                    if (c.path && self.term.full)
                        || (c.tone == Tone::Bold && c.text.width() + 17 > self.term.width)
                    {
                        self.line(h, Tone::Bold);
                        self.exact(&c.text);
                    } else {
                        let path_width = if self.term.width < 33 {
                            self.term.width
                        } else {
                            self.term.width - 17
                        };
                        let value = if c.path {
                            middle(&c.text, path_width)
                        } else {
                            c.text
                        };
                        self.field(h, value, c.tone)
                    }
                }
            }
            return;
        }
        let head = headers
            .iter()
            .zip(&rows[0])
            .map(|(h, c)| Cell {
                numeric: c.numeric,
                ..Cell::new(h, Tone::Bold)
            })
            .collect();
        for mut row in std::iter::once(head).chain(rows) {
            if row[0].text.width() > id_limit {
                self.line(headers[0], Tone::Bold);
                self.exact(&row[0].text);
                row[0].text.clear();
            }
            for (i, c) in row.into_iter().enumerate() {
                if i > 0 {
                    self.text.push_str("  ")
                }
                let value = middle(&c.text, sizes[i]);
                let spaces = " ".repeat(sizes[i].saturating_sub(value.width()));
                if c.numeric {
                    self.text.push_str(&spaces)
                }
                self.text.push_str(&c.tone.paint(&value, self.term.color));
                if !c.numeric && i + 1 < sizes.len() {
                    self.text.push_str(&spaces)
                }
            }
            self.text.push('\n');
        }
    }
}
