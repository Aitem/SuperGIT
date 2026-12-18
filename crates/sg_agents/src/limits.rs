//! The account an agent's CLI works under and its plan's usage limits, as
//! the CLI reports them (`sg_claude::limits`, `sg_codex::limits` read them).

use std::time::SystemTime;

/// Who is signed in and how much of each window is used.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Limits {
    /// The account's email; none for API keys and accounts without one.
    pub email: Option<String>,
    /// The plan's windows, in the CLI's order (the shortest first); none
    /// when the account pays per use.
    pub windows: Vec<Limit>,
}

/// One window of a plan: a share of it used, until it starts over.
#[derive(Clone, Debug, PartialEq)]
pub struct Limit {
    /// What the window is, in the CLI's words: "Current session",
    /// "Weekly limit".
    pub label: String,
    /// Share of the window used, 0–100.
    pub percent: f64,
    /// When the window starts over.
    pub resets_at: Option<SystemTime>,
    pub severity: Severity,
}

/// How close a window is to its end, for its color.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    #[default]
    Normal,
    Warning,
    Critical,
}

impl Severity {
    /// A server's word for it (`normal`, `warning`, `critical`).
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "normal" => Some(Self::Normal),
            "warning" => Some(Self::Warning),
            "critical" => Some(Self::Critical),
            _ => None,
        }
    }

    /// For CLIs that do not grade a window: graded as Claude's meter
    /// grades it (a warning from 75% used, critical from 90%).
    pub fn of_percent(percent: f64) -> Self {
        if percent >= 90. {
            Self::Critical
        } else if percent >= 75. {
            Self::Warning
        } else {
            Self::Normal
        }
    }
}

impl Limits {
    /// The window nearest its end: the one a single figure shows.
    pub fn headline(&self) -> Option<&Limit> {
        self.windows
            .iter()
            .max_by(|a, b| a.percent.total_cmp(&b.percent))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limit(label: &str, percent: f64) -> Limit {
        Limit {
            label: label.into(),
            percent,
            resets_at: None,
            severity: Severity::of_percent(percent),
        }
    }

    #[test]
    fn grades_and_picks_the_fullest_window() {
        assert_eq!(Severity::of_percent(74.9), Severity::Normal);
        assert_eq!(Severity::of_percent(75.), Severity::Warning);
        assert_eq!(Severity::of_percent(90.), Severity::Critical);
        assert_eq!(Severity::parse("warning"), Some(Severity::Warning));
        assert_eq!(Severity::parse("unknown"), None);
        let limits = Limits {
            email: None,
            windows: vec![limit("5h limit", 12.), limit("Weekly limit", 37.)],
        };
        assert_eq!(
            limits.headline().map(|l| l.label.as_str()),
            Some("Weekly limit")
        );
        assert_eq!(Limits::default().headline(), None);
    }
}
