//! Human output lives here. Build a View from observations, then write it once.
//! Keep JSON, persisted reports and provider policies independent of presentation.
//! See DESIGN.md for layout, wording, style and testing conventions.
pub mod diagnostics;
mod layout;
pub mod progress;
mod style;
pub mod terminal;
mod views;
pub(crate) mod walk;
pub(crate) mod wizard;

use crate::{Context, Outcome, Report};
use Tone::*;
use layout::Cell;
pub use layout::{View, literal};
use std::io::{self, Write};
use style::{Tone, words};
pub use terminal::Terminal;

/// Clap wraps descriptions but leaves long usage strings and option names intact.
pub fn help(rendered: &clap::builder::StyledStr, width: usize, color: bool) -> String {
    use unicode_width::UnicodeWidthStr;
    let plain = rendered.to_string();
    let styled = rendered.ansi().to_string();
    let mut v = View::new(Terminal {
        width,
        color,
        full: true,
        verbose: false,
    });
    for (line, ansi) in plain.lines().zip(styled.lines()) {
        if line.width() > width {
            v.line(line.trim_start(), Normal);
        } else {
            v.text.push_str(if color { ansi } else { line });
            v.text.push('\n');
        }
    }
    v.text
}

pub fn output(text: &str) {
    // Losing the reader must never interrupt a live maintenance transaction.
    if let Err(err) = io::stdout().lock().write_all(text.as_bytes())
        && err.kind() != io::ErrorKind::BrokenPipe
    {
        let _ = writeln!(io::stderr().lock(), "Cannot write output ({err})");
    }
}

pub fn phase_result(ctx: &Context<'_>, phase: &str, report: &Report) {
    let mut v = View::new(ctx.out);
    v.report(ctx, Some(phase), report);
    v.send();
}

pub fn run_header(
    ctx: &Context<'_>,
    step: crate::Step,
    mode: crate::model::RebootMode,
    now: bool,
    resume: bool,
) {
    use crate::Step;
    let mut v = View::new(ctx.out);
    if step == Step::Disk {
        v.heading("Storage report")
    } else if ctx.dry_run {
        v.heading("Maintenance preview");
        v.line("No changes will be applied", Info);
    } else if resume {
        v.heading("Resuming maintenance")
    } else {
        v.heading("Maintenance run")
    }
    if step != Step::Cycle && step != Step::Disk {
        v.field("Step", words(step.name()), Bold)
    }
    if matches!(step, Step::Cycle | Step::Reboot) {
        v.policy(mode, &ctx.config.reboot.window, now);
    }
    v.space();
    v.send();
}

#[cfg(test)]
mod tests;
