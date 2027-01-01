// SPDX-License-Identifier: MIT OR Apache-2.0
//! Search by word: a photo's file name, and the labels it was given when it
//! was indexed. It needs no model, so it is what a search has before one is
//! downloaded.
//!
//! Every word of the query has to match, or "two people" would return each
//! photo with anyone in it. Labels are English, whatever the app's language.

use unicode_normalization_alignments::UnicodeNormalization;

/// A label and how sure of it the classifier was, 0 to 1.
pub type Label = (String, f32);

/// Below this a label counts for nothing. On the 77 photos of the search
/// prototype every "flower", "bridge", "fish" and "museum" at 0.3 was right,
/// while "art" went from 1 wrong photo in 7 to 5 in 13 at 0.15.
const MIN_CONFIDENCE: f32 = 0.3;

/// The labels a search by word goes by, to read: `palm_tree` as "palm tree".
pub fn sure_labels(labels: &[Label]) -> Vec<String> {
    labels
        .iter()
        .filter(|(_, sure)| *sure >= MIN_CONFIDENCE)
        .map(|(label, _)| label.replace('_', " "))
        .collect()
}

/// Words that say nothing of a photo.
const SKIPPED: [&str; 14] = [
    "a", "an", "and", "at", "by", "for", "from", "in", "of", "on", "or", "the", "to", "with",
];

/// The words typed, ready to compare.
pub struct Words(Vec<String>);

/// How a photo matches, best first.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    /// Every word is in its file name, or its folders' where those count.
    Name,
    /// Some word is a label. The least sure of those used.
    Label(f32),
}

impl Words {
    pub fn new(text: &str) -> Self {
        let text = fold(text);
        let all = || words(&text).map(str::to_string);
        let said: Vec<String> = all().filter(|w| !SKIPPED.contains(&w.as_str())).collect();
        Self(if said.is_empty() {
            all().collect()
        } else {
            said
        })
    }

    /// Whether a word has a digit, as a camera's file names do. One found in
    /// a file name is a photo asked for by name.
    pub fn has_number(&self) -> bool {
        self.0.iter().any(|w| has_digit(w))
    }

    /// `name` is the photo's file name, with the folders it lies in before it
    /// where a search looks at those too.
    pub fn hit(&self, name: &str, labels: &[Label]) -> Option<Hit> {
        if self.0.is_empty() {
            return None;
        }
        let name = fold(name);
        let mut hit = Hit::Name;
        for word in &self.0 {
            if in_name(word, &name) {
                continue;
            }
            let sure = labels
                .iter()
                .filter(|(label, sure)| *sure >= MIN_CONFIDENCE && in_label(word, label))
                .map(|(_, sure)| *sure)
                .max_by(f32::total_cmp)?;
            hit = Hit::Label(match hit {
                Hit::Name => sure,
                Hit::Label(least) => least.min(sure),
            });
        }
        Some(hit)
    }
}

/// Lowercase, with accents dropped: a Mac stores "é" in a file name as one
/// character or two, and a search for "Zurich" should find "Zürich".
fn fold(text: &str) -> String {
    let bare: String = text
        .nfkd()
        .map(|(c, _)| c)
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .collect();
    bare.nfc().flat_map(|(c, _)| c.to_lowercase()).collect()
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
}

fn has_digit(word: &str) -> bool {
    word.bytes().any(|b| b.is_ascii_digit())
}

/// A name's word that starts with `word`. A number, or a word of a script
/// that puts no spaces between words, may sit anywhere: "4259" finds
/// `DSC04259`.
fn in_name(word: &str, name: &str) -> bool {
    let long = word.chars().count();
    if !word.is_ascii() || has_digit(word) && long >= 3 {
        return name.contains(word);
    }
    words(name).any(|w| {
        if long >= 2 && !has_digit(word) {
            w.starts_with(word)
        } else {
            w == word
        }
    })
}

/// `label` is a classifier's, such as `palm_tree`. Whole words only, or
/// "car" would find each carnival.
fn in_label(word: &str, label: &str) -> bool {
    label.split('_').any(|w| singular(w) == singular(word))
}

/// `word` without its English plural ending. It only has to give a word and
/// its plural the same answer, not a right one.
fn singular(word: &str) -> std::borrow::Cow<'_, str> {
    if word.len() > 4 {
        if let Some(stem) = word.strip_suffix("ies") {
            return format!("{stem}y").into();
        }
        if let Some(stem) = word.strip_suffix("es") {
            if ["s", "x", "ch", "sh"].iter().any(|e| stem.ends_with(e)) {
                return stem.into();
            }
        }
    }
    match word.strip_suffix('s') {
        Some(stem) if word.len() > 3 && !stem.ends_with('s') => stem.into(),
        _ => word.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(all: &[(&str, f32)]) -> Vec<Label> {
        all.iter().map(|(l, c)| (l.to_string(), *c)).collect()
    }

    fn named(query: &str, name: &str) -> bool {
        Words::new(query).hit(name, &[]) == Some(Hit::Name)
    }

    #[test]
    fn a_file_name_is_found_by_its_words_or_its_number() {
        assert!(named("hunting", "Huntington-Library_01.jpg"));
        assert!(named("library huntington", "Huntington-Library_01.jpg"));
        assert!(named("4259", "DSC04259.ARW"));
        assert!(named("dsc04259.arw", "DSC04259.ARW"));
        assert!(named("IMG_1234", "IMG_1234.heic"));
        assert!(!named("cat", "location.jpg"), "the start of a word");
        assert!(!named("2", "DSC04259.ARW"), "a digit is in most names");
        assert!(!named("huntington beach", "Huntington-Library_01.jpg"));
        assert!(named("tokyo 0012", "2024/Tokyo trip/DSC00123.ARW"));
    }

    #[test]
    fn accents_and_scripts_without_spaces_match() {
        assert!(named("zurich", "Zu\u{308}rich.jpg"));
        assert!(named("Z\u{fc}rich", "Zu\u{308}rich.jpg"));
        assert!(named("旅行", "2024京都旅行.jpg"));
        assert!(named("ガ", "カ\u{3099}ラス.jpg"));
    }

    #[test]
    fn every_word_must_match_a_label_or_the_name() {
        let shown = labels(&[("people", 0.9), ("palm_tree", 0.6), ("dog", 0.2)]);
        let hit = |q: &str| Words::new(q).hit("beach-01.jpg", &shown);
        assert_eq!(hit("people"), Some(Hit::Label(0.9)));
        assert_eq!(hit("palm trees"), Some(Hit::Label(0.6)));
        assert_eq!(hit("people and trees"), Some(Hit::Label(0.6)));
        assert_eq!(hit("people on the beach"), Some(Hit::Label(0.9)));
        assert_eq!(hit("two people"), None);
        assert_eq!(hit("dog"), None, "too unsure");
        assert_eq!(hit("peo"), None, "a label takes a whole word");
    }

    #[test]
    fn plurals_match_both_ways() {
        for (a, b) in [
            ("dogs", "dog"),
            ("berries", "berry"),
            ("beaches", "beach"),
            ("glass", "glasses"),
            ("bus", "bus"),
        ] {
            assert!(in_label(a, b) && in_label(b, a), "{a} {b}");
        }
        assert!(!in_label("car", "carnival"));
    }

    #[test]
    fn a_query_of_only_small_words_or_none_is_safe() {
        assert!(named("the", "the-end.jpg"));
        assert_eq!(Words::new("  ?! ").hit("a.jpg", &[]), None);
    }
}
