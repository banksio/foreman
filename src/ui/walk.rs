//! Render each review step before reading an explicit answer.
use super::*;
use crate::{AppResult, Error, process};
use std::io::IsTerminal;

pub(crate) struct Walk(pub Terminal);
impl Walk {
    pub fn step(&self, title: &str, lines: impl IntoIterator<Item = impl std::fmt::Display>) {
        let mut v = View::new(self.0);
        v.heading(title);
        for line in lines {
            v.line(line, Normal)
        }
        v.send()
    }
    pub fn ask(&self, question: &str) -> AppResult<String> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err(Error::invalid(
                "Use a terminal for guided migration or review --dry-run and --save-plan before --apply",
            ));
        }
        let mut v = View::new(self.0);
        v.line(question, Info);
        v.send();
        io::stdout().flush()?;
        // Signal handlers set a cancellation flag. Avoid a restarted blocking read.
        let mut fd = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        while !process::interrupted() {
            // SAFETY: one initialized pollfd, valid for the duration of poll.
            let ready = unsafe { libc::poll(&mut fd, 1, 200) };
            if ready == 0 {
                continue;
            }
            if ready < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            let mut line = String::new();
            if io::stdin().read_line(&mut line)? == 0 {
                break;
            }
            return Ok(line.trim().into());
        }
        Err(Error::blocked("Migration cancelled"))
    }
    pub fn choice(&self, question: &str, default: bool) -> AppResult<bool> {
        loop {
            match self
                .ask(&format!(
                    "{question} {}",
                    if default { "[Y/n]" } else { "[y/N]" }
                ))?
                .to_ascii_lowercase()
                .as_str()
            {
                "" => return Ok(default),
                "y" | "yes" => return Ok(true),
                "n" | "no" => return Ok(false),
                _ => continue,
            }
        }
    }
}
