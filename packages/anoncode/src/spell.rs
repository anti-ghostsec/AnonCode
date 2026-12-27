//! Spellcheck for the message box, as a browser does it: misspelled words
//! are underlined, and right-clicking one offers fixes and "Add to
//! dictionary". Nothing is changed by itself.
//!
//! The dictionary is the system's Hunspell one for the person's language
//! (`/usr/share/hunspell/<lang>.dic`) when there is one, otherwise the US
//! English one built in (SCOWL, see assets/dict/LICENSE-en_US). It loads in
//! the background; until it has, nothing is underlined.
//!
//! Code, paths, addresses, commands and names written like code are left
//! alone: anything in backticks, words with digits or `/ . _ @ :` in them,
//! words in capitals or with a capital inside (`HashMap`, `GPU`), and the
//! word being typed.

use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::{Mutex, OnceLock};

const BUILT_IN_AFF: &str = include_str!("../assets/dict/en_US.aff");
const BUILT_IN_DIC: &str = include_str!("../assets/dict/en_US.dic");

struct Speller {
    dict: spellbook::Dictionary,
    /// Words the person added, lowercase.
    own: BTreeSet<String>,
}

static SPELLER: OnceLock<Mutex<Option<Speller>>> = OnceLock::new();
/// The last text checked and what was found in it: the box is laid out every frame.
static LAST: Mutex<Option<(String, Option<usize>, Vec<Range<usize>>)>> = Mutex::new(None);

fn speller() -> &'static Mutex<Option<Speller>> {
    SPELLER.get_or_init(|| Mutex::new(None))
}

/// Loads the dictionary in the background, with the person's own words.
pub fn start(own: Vec<String>) {
    let cell = speller();
    std::thread::spawn(move || {
        let dict = system_dictionary().or_else(|| spellbook::Dictionary::new(BUILT_IN_AFF, BUILT_IN_DIC).ok());
        if let Some(dict) = dict {
            let own = own.into_iter().chain(OWN.lock().unwrap().iter().cloned()).map(|w| w.to_lowercase()).collect();
            *cell.lock().unwrap() = Some(Speller { dict, own });
            *LAST.lock().unwrap() = None;
        }
    });
}

/// The system's dictionary for $LANG (en_GB, de_DE…), when it has one.
fn system_dictionary() -> Option<spellbook::Dictionary> {
    let lang = std::env::var("LC_ALL").ok().filter(|l| !l.is_empty()).or_else(|| std::env::var("LANG").ok())?;
    let name = lang.split(['.', '@']).next().unwrap_or("").to_string();
    if name.len() < 2 || name == "C" || name == "POSIX" {
        return None;
    }
    let dir = std::path::Path::new("/usr/share/hunspell");
    let aff = std::fs::read_to_string(dir.join(format!("{name}.aff"))).ok()?;
    let dic = std::fs::read_to_string(dir.join(format!("{name}.dic"))).ok()?;
    spellbook::Dictionary::new(&aff, &dic).ok()
}

/// The person's own words, as saved in their settings.
pub fn set_own(own: &[String]) {
    if let Some(s) = speller().lock().unwrap().as_mut() {
        s.own = own.iter().map(|w| w.to_lowercase()).collect();
    }
    *OWN.lock().unwrap() = own.to_vec();
    *LAST.lock().unwrap() = None;
}

/// Own words given before the dictionary had loaded.
static OWN: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Words the person added to the dictionary this run (saved by the caller).
pub fn add(word: &str) {
    if let Some(s) = speller().lock().unwrap().as_mut() {
        s.own.insert(word.to_lowercase());
    }
    *LAST.lock().unwrap() = None;
}

/// Up to five fixes for `word`, best first.
pub fn suggest(word: &str) -> Vec<String> {
    let guard = speller().lock().unwrap();
    let Some(s) = guard.as_ref() else { return Vec::new() };
    let mut out = Vec::new();
    s.dict.suggest(word, &mut out);
    // Closest first: the dictionary's own order often puts a rarer word first.
    out.sort_by(|a, b| slip(word, a).total_cmp(&slip(word, b)));
    out.truncate(5);
    out
}

/// How far `typed` is from `meant`, counting the usual typing slips as
/// smaller: a doubled letter missed or added (half), two letters swapped
/// (three quarters), a letter wrong, missing or extra (one). Case is ignored.
fn slip(typed: &str, meant: &str) -> f32 {
    let a: Vec<char> = typed.to_lowercase().chars().collect();
    let b: Vec<char> = meant.to_lowercase().chars().collect();
    let mut d = vec![vec![0.0f32; b.len() + 1]; a.len() + 1];
    for i in 0..=a.len() {
        d[i][0] = i as f32;
    }
    for j in 0..=b.len() {
        d[0][j] = j as f32;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let same = a[i - 1] == b[j - 1];
            let mut best = d[i - 1][j - 1] + if same { 0.0 } else { 1.0 };
            // An extra letter typed: cheap when it repeats the one before.
            best = best.min(d[i - 1][j] + if i >= 2 && a[i - 1] == a[i - 2] { 0.5 } else { 1.0 });
            // A letter left out: cheap when the word has it doubled.
            best = best.min(d[i][j - 1] + if j >= 2 && b[j - 1] == b[j - 2] { 0.5 } else { 1.0 });
            if i >= 2 && j >= 2 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(d[i - 2][j - 2] + 0.75);
            }
            d[i][j] = best;
        }
    }
    d[a.len()][b.len()]
}

/// The words in `text` to underline, as byte ranges. `cursor` is the
/// cursor's byte offset: the word it is at the end of is being typed and is
/// left alone.
pub fn misspelled(text: &str, cursor: Option<usize>) -> Vec<Range<usize>> {
    if let Some((t, c, found)) = LAST.lock().unwrap().as_ref() {
        if t == text && *c == cursor {
            return found.clone();
        }
    }
    let found: Vec<Range<usize>> = {
        let guard = speller().lock().unwrap();
        match guard.as_ref() {
            Some(s) => words(text).into_iter().filter(|r| cursor != Some(r.end) && !known(s, &text[r.clone()])).collect(),
            None => return Vec::new(),
        }
    };
    *LAST.lock().unwrap() = Some((text.to_string(), cursor, found.clone()));
    found
}

fn known(s: &Speller, word: &str) -> bool {
    s.own.contains(&word.to_lowercase()) || s.dict.check(word) || s.dict.check(&word.replace('’', "'"))
}

/// The words worth checking, with where they are.
pub fn words(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    // Inside backticks (inline code or a fenced block) nothing is checked.
    let mut in_code = false;
    let mut at = 0;
    for token in text.split_inclusive(|c: char| c.is_whitespace()) {
        let start = at;
        at += token.len();
        let token = token.trim_end();
        let ticks = token.matches('`').count();
        let was_code = in_code;
        if ticks % 2 == 1 {
            in_code = !in_code;
        }
        if was_code || ticks > 0 {
            continue;
        }
        let trim = |c: char| matches!(c, ',' | '.' | ';' | ':' | '!' | '?' | '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | '*' | '“' | '”' | '‘' | '’' | '…');
        let word = token.trim_start_matches(trim);
        let lead = token.len() - word.len();
        let word = word.trim_end_matches(trim);
        if word.is_empty() || word.chars().any(|c| !(c.is_alphabetic() || matches!(c, '\'' | '’' | '-'))) {
            continue;
        }
        // Hyphenated words are checked part by part.
        let mut part_at = start + lead;
        for part in word.split('-') {
            let range = part_at..part_at + part.len();
            part_at += part.len() + 1;
            let letters: Vec<char> = part.chars().filter(|c| c.is_alphabetic()).collect();
            if letters.len() < 2 || letters.iter().skip(1).any(|c| c.is_uppercase()) {
                continue;
            }
            out.push(range);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picked(text: &str) -> Vec<&str> {
        words(text).into_iter().map(|r| &text[r]).collect()
    }

    #[test]
    fn code_paths_and_names_are_left_alone() {
        assert_eq!(picked("Fix the HashMap in src/main.rs, see `cargo bulid` and GPU."), ["Fix", "the", "in", "see", "and"]);
        assert_eq!(picked("email me@x.org or visit https://x.org (soon!)"), ["email", "or", "visit", "soon"]);
        assert_eq!(picked("```\nlet teh = 1;\n```\nwell-knwon don't"), ["well", "knwon", "don't"]);
        assert_eq!(picked("v2 and /review x"), ["and"]);
    }

    #[test]
    fn misspelled_words_are_found_but_not_the_one_being_typed() {
        start(Vec::new());
        for _ in 0..200 {
            if speller().lock().unwrap().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let text = "Teh quick brwon fox";
        let found: Vec<&str> = misspelled(text, None).into_iter().map(|r| &text[r]).collect();
        assert_eq!(found, ["Teh", "brwon"]);
        let found: Vec<&str> = misspelled(text, Some(15)).into_iter().map(|r| &text[r]).collect();
        assert_eq!(found, ["Teh"]);
        assert_eq!(suggest("brwon").first().map(String::as_str), Some("brown"));
        assert_eq!(suggest("speling").first().map(String::as_str), Some("spelling"));
        assert_eq!(suggest("wnat").first().map(String::as_str), Some("want"));
        add("brwon");
        assert_eq!(misspelled(text, None).len(), 1);
    }
}
