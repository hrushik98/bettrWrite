//! Word-level diff for the preview window.

use std::time::Duration;

use similar::{Algorithm, ChangeTag, TextDiff};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Same,
    Removed,
    Added,
}

/// Unchanged text followed by one edit.
#[derive(Default)]
struct Hunk {
    same: String,
    removed: String,
    added: String,
}

impl Hunk {
    fn size(&self) -> usize {
        self.removed.len().max(self.added.len())
    }
}

/// Concatenating `Same` + `Removed` gives `before`; `Same` + `Added` gives `after`.
pub fn words(before: &str, after: &str) -> Vec<(Change, String)> {
    // After the timeout the rest is reported as one coarse, but still correct, replacement.
    let diff = TextDiff::configure()
        // The fastest one on long texts with scattered corrections.
        .algorithm(Algorithm::Patience)
        .timeout(Duration::from_millis(500))
        .diff_unicode_words(before, after);

    let mut hunks = vec![Hunk::default()];
    for change in diff.iter_all_changes() {
        if change.tag() == ChangeTag::Equal && hunks[hunks.len() - 1].size() > 0 {
            hunks.push(Hunk::default());
        }
        let last = hunks.len() - 1;
        let hunk = &mut hunks[last];
        match change.tag() {
            ChangeTag::Equal => hunk.same.push_str(change.value()),
            ChangeTag::Delete => hunk.removed.push_str(change.value()),
            ChangeTag::Insert => hunk.added.push_str(change.value()),
        }
    }

    let mut merged: Vec<Hunk> = Vec::new();
    for hunk in hunks {
        match merged.last_mut() {
            Some(previous) if is_noise(&hunk.same, previous.size(), hunk.size()) => {
                for (side, text) in [
                    (&mut previous.removed, &hunk.removed),
                    (&mut previous.added, &hunk.added),
                ] {
                    side.push_str(&hunk.same);
                    side.push_str(text);
                }
            }
            _ => merged.push(hunk),
        }
    }

    merged
        .into_iter()
        .flat_map(|hunk| {
            [
                (Change::Same, hunk.same),
                (Change::Removed, hunk.removed),
                (Change::Added, hunk.added),
            ]
        })
        .filter(|(_, text)| !text.is_empty())
        .collect()
}

/// Whether text that matches between two edits is a coincidence, such as the spaces and small
/// words of a rewritten sentence. Line breaks always count, so paragraphs stay side by side.
fn is_noise(same: &str, edit_before: usize, edit_after: usize) -> bool {
    let smaller_edit = edit_before.min(edit_after);
    smaller_edit > 0
        && !same.contains('\n')
        && (same.trim().is_empty() || same.len() <= smaller_edit)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn check(before: &str, after: &str) -> Vec<(Change, String)> {
        let diff = words(before, after);
        let side = |change| -> String {
            diff.iter()
                .filter(|(c, _)| *c == Change::Same || *c == change)
                .map(|(_, text)| text.as_str())
                .collect()
        };
        assert_eq!(side(Change::Removed), before);
        assert_eq!(side(Change::Added), after);
        for pair in diff.windows(2) {
            assert_ne!(pair[0].0, pair[1].0, "unmerged segments in {diff:?}");
        }
        assert!(diff.iter().all(|(_, text)| !text.is_empty()));
        diff
    }

    fn segments(diff: &[(Change, String)]) -> Vec<(Change, &str)> {
        diff.iter().map(|(c, t)| (*c, t.as_str())).collect()
    }

    /// Small deterministic generator (xorshift), so failures can be reproduced.
    struct Random(u64);

    impl Random {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }

        fn text(&mut self, max_words: usize) -> String {
            const PARTS: &[&str] = &[
                "the",
                "cat",
                "a",
                "I",
                "don't",
                " ",
                " ",
                " ",
                "  ",
                "\n",
                "\n\n",
                "\r\n",
                "\t",
                ".",
                ",",
                "నమస్కారం",
                "తెలుగు",
                "భాష",
                "సాఫ్ట్\u{200c}వేర్",
                "नमस्ते",
                "你好",
                "世界",
                "مرحبا",
                "👩‍👩‍👧‍👦",
                "🇮🇳",
                "e\u{301}",
                "\u{301}",
                "\u{200d}",
                "\u{feff}",
                "\u{0}",
                "3.14",
                "foo_bar",
            ];
            (0..self.below(max_words + 1))
                .map(|_| PARTS[self.below(PARTS.len())])
                .collect()
        }
    }

    #[test]
    fn both_sides_can_be_rebuilt() {
        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        for _ in 0..2000 {
            let before = random.text(30);
            let after = random.text(30);
            check(&before, &after);

            // Texts that share most of their content, like a correction.
            let cut = before.floor_char_boundary(random.below(before.len() + 1));
            let edited = format!("{}{}{}", &before[..cut], random.text(3), &before[cut..]);
            check(&before, &edited);
        }
    }

    #[test]
    fn empty_and_equal() {
        assert_eq!(check("", ""), []);
        assert_eq!(segments(&check("a b", "a b")), [(Change::Same, "a b")]);
        assert_eq!(segments(&check("", "a b")), [(Change::Added, "a b")]);
        assert_eq!(segments(&check("a b", "")), [(Change::Removed, "a b")]);
    }

    #[test]
    fn a_correction_touches_only_its_word() {
        assert_eq!(
            segments(&check(
                "She go to school every day.",
                "She goes to school every day."
            )),
            [
                (Change::Same, "She "),
                (Change::Removed, "go"),
                (Change::Added, "goes"),
                (Change::Same, " to school every day."),
            ]
        );
    }

    #[test]
    fn a_rewrite_is_one_block_per_line() {
        let diff = check(
            "hey can u send me the report asap\nthx a lot",
            "Could you please share the document soon?\nMany thanks!",
        );
        assert_eq!(
            segments(&diff),
            [
                (Change::Removed, "hey can u send me the report asap"),
                (Change::Added, "Could you please share the document soon?"),
                (Change::Same, "\n"),
                (Change::Removed, "thx a lot"),
                (Change::Added, "Many thanks!"),
            ]
        );
    }

    #[test]
    fn fast_on_100_kb() {
        let mut random = Random(42);
        let mut long_text = || {
            let mut text = String::new();
            while text.len() < 100_000 {
                text += &random.text(200);
                text += &random.below(5000).to_string();
            }
            text
        };
        let (before, after) = (long_text(), long_text());
        let unbroken = "x".repeat(100_000);
        for (before, after) in [
            (before.as_str(), after.as_str()),
            (&before, &before.replace("cat", "dog")),
            (&unbroken, &unbroken.replacen('x', "y", 1)),
        ] {
            let start = Instant::now();
            check(before, after);
            let elapsed = start.elapsed();
            println!("{elapsed:?}");
            assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
        }
    }
}
