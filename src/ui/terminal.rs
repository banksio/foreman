use crate::{Cli, Colors};
use std::io::{self, IsTerminal};
use std::os::fd::AsFd;

pub fn width(stream: impl AsFd) -> usize {
    terminal_size::terminal_size_of(stream)
        .map(|(w, _)| usize::from(w.0))
        .filter(|n| *n > 0)
        .or_else(|| {
            std::env::var("COLUMNS")
                .ok()?
                .parse()
                .ok()
                .filter(|n| *n > 0)
        })
        .unwrap_or(80)
        .clamp(1, 4096)
}

#[derive(Clone, Copy)]
pub struct Terminal {
    pub width: usize,
    pub color: bool,
    pub full: bool,
    pub verbose: bool,
}

impl Terminal {
    pub fn output(cli: &Cli) -> Self {
        let tty = io::stdout().is_terminal();
        Self {
            width: if tty { width(io::stdout()) } else { usize::MAX },
            color: !cli.json && cli.color.enabled(tty),
            full: cli.no_truncate || !tty,
            verbose: cli.verbose,
        }
    }
    pub fn error(color: Colors, json: bool, verbose: bool) -> Self {
        let tty = io::stderr().is_terminal();
        Self {
            width: if tty { width(io::stderr()) } else { usize::MAX },
            color: !json && color.enabled(tty),
            full: true,
            verbose,
        }
    }
}
