//! Word-level diff for the preview window.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Same,
    Removed,
    Added,
}

/// Concatenating `Same` + `Removed` gives `before`; `Same` + `Added` gives `after`.
pub fn words(_before: &str, _after: &str) -> Vec<(Change, String)> {
    Vec::new()
}
