//! The models an agent offers, as its own CLI lists them.

/// One model of an agent's catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    /// What selects it: a model id, or an alias (Claude's `opus`).
    pub id: String,
    /// The id a session on it reports: `id`, unless that is an alias.
    pub resolved: String,
    pub label: String,
    /// The effort levels it takes; none when it has no such setting.
    pub efforts: Vec<String>,
    pub default_effort: Option<String>,
    pub is_default: bool,
    /// A previous version, listed apart from the current ones.
    pub older: bool,
}
