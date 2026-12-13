//! Apply colour only after measuring and fitting plain text.
use crate::Outcome;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tone {
    Normal,
    Bold,
    Good,
    Info,
    Caution,
    Bad,
    Muted,
}

impl Tone {
    pub fn paint(self, text: &str, enabled: bool) -> String {
        if !enabled || text.is_empty() {
            return text.into();
        }
        let code = match self {
            Self::Normal => return text.into(),
            Self::Bold => "1",
            Self::Good => "32",
            Self::Info => "36",
            Self::Caution => "33",
            Self::Bad => "31",
            Self::Muted => "90",
        };
        format!("\x1b[{code}m{text}\x1b[0m")
    }
}

impl From<Outcome> for Tone {
    fn from(value: Outcome) -> Self {
        match value {
            Outcome::Completed | Outcome::Unchanged => Self::Good,
            Outcome::Skipped => Self::Muted,
            Outcome::Blocked | Outcome::Busy | Outcome::Waiting => Self::Caution,
            Outcome::Failed | Outcome::Invalid => Self::Bad,
        }
    }
}

pub fn words(code: &str) -> String {
    let mut text = code.replace('_', " ");
    if let Some(first) = text.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    text
}
