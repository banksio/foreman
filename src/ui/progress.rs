use super::{layout::middle, terminal};
use crate::{Context, providers};
use std::io::{self, Write};

pub fn apt(label: &str, stage: &str, percent: u8) {
    let width = terminal::width(io::stderr()).saturating_sub(1);
    let slots = width.saturating_sub(label.len() + 21).min(30);
    let filled = usize::from(percent) * slots / 100;
    let line = if slots >= 8 {
        format!(
            "{label} {stage:<11} [{}{}] {percent:>3}%",
            "#".repeat(filled),
            "-".repeat(slots - filled)
        )
    } else if width >= 18 {
        format!("{stage:<11} {percent:>3}%")
    } else {
        format!("{percent:>3}%")
    };
    let mut stream = io::stderr().lock();
    let rendered = middle(&line, width);
    let pad = width.saturating_sub(unicode_width::UnicodeWidthStr::width(rendered.as_str()));
    let _ = write!(stream, "\r{rendered}{}", " ".repeat(pad));
    let _ = stream.flush();
}

pub fn emit_provider_event(ctx: &Context<'_>, event: providers::Event) {
    if let providers::Event::PhaseStarted { module, phase } = event
        && ctx.progress
    {
        ctx.err
            .activity(&format!("Running {} with {module}", phase.name()));
    }
}
