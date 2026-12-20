use std::collections::HashMap;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// Normalizes one raw word: lowercase, ligatures split (`ﬁ` -> `fi`) and
/// accents removed (`Généralités` -> `generalites`), so that a query typed
/// without accents still matches.
pub fn normalize(word: &str) -> String {
    word.nfkd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

/// Walks `text` and calls `f(normalized_token, byte_start, byte_end)` for every
/// token. A token is a run of alphanumeric characters, so `token;`, `(token)`
/// and `l'token` all give `token`. A trailing `+` / `#` run is kept when it
/// ends the word, so `C++` and `C#` stay searchable.
///
/// The byte offsets point into the original `text`, which is what the snippet
/// builder uses to highlight hits.
pub fn for_each_token<F: FnMut(String, usize, usize)>(text: &str, mut f: F) {
    let mut start: Option<usize> = None;
    let mut iter = text.char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        if c.is_alphanumeric() {
            if start.is_none() {
                start = Some(i);
            }
            continue;
        }
        if let Some(s) = start.take() {
            let mut end = i;
            if c == '+' || c == '#' {
                // look ahead: keep "c++" / "c#" but not "a+b"
                let rest = &text[i..];
                let run = rest.chars().take_while(|&x| x == c).count();
                let after = rest[run..].chars().next();
                if run <= 2 && !after.is_some_and(char::is_alphanumeric) {
                    end = i + run;
                    for _ in 1..run {
                        iter.next();
                    }
                }
            }
            emit(text, s, end, &mut f);
        }
    }
    if let Some(s) = start {
        emit(text, s, text.len(), &mut f);
    }
}

fn emit<F: FnMut(String, usize, usize)>(text: &str, s: usize, e: usize, f: &mut F) {
    let tok = normalize(&text[s..e]);
    // NFKD can expand one char into separators (e.g. "½" -> "1⁄2"); keep it
    // simple and drop anything that normalized to nothing.
    if !tok.is_empty() {
        f(tok, s, e);
    }
}

pub fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    for_each_token(text, |t, _, _| tokens.push(t));
    tokens
}

pub fn count_individual_token(tokens: Vec<String>) -> HashMap<String, u32> {
    let mut counts: HashMap<String, u32> = HashMap::new();
    for tok in tokens {
        *counts.entry(tok).or_insert(0) += 1;
    }
    counts
}

/// Cleans text coming out of a PDF before it is stored:
/// - joins words split across lines with a hyphen ("informa-\ntion")
/// - collapses all whitespace runs into a single space
/// - turns control characters (NUL, escape sequences, …) into spaces, so
///   they never reach a terminal or the web UI
pub fn clean_extracted_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut pending_space = false;
    while i < chars.len() {
        let c = chars[i];
        if c == '-' && i > 0 && chars[i - 1].is_lowercase() {
            // hyphen at end of line followed by a lowercase letter: rejoin
            let mut j = i + 1;
            let mut saw_newline = false;
            while j < chars.len() && chars[j].is_whitespace() {
                saw_newline |= chars[j] == '\n';
                j += 1;
            }
            if saw_newline && j < chars.len() && chars[j].is_lowercase() {
                i = j;
                continue;
            }
        }
        if c.is_whitespace() || c.is_control() {
            pending_space = !out.is_empty();
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(c);
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_text() {
        let tokens = tokenize("hello, how are you doing? hello");
        assert_eq!(tokens, vec!["hello", "how", "are", "you", "doing", "hello"]);
    }

    #[test]
    fn tokenize_splits_on_punctuation_and_folds_accents() {
        let tokens = tokenize("Généralités sur l'oscillation (forcée); x/y");
        assert_eq!(
            tokens,
            vec!["generalites", "sur", "l", "oscillation", "forcee", "x", "y"]
        );
    }

    #[test]
    fn tokenize_ligatures_and_cpp() {
        assert_eq!(
            tokenize("ﬁle in C++ and C#, a+b"),
            vec!["file", "in", "c++", "and", "c#", "a", "b"]
        );
    }

    #[test]
    fn token_offsets_point_into_original() {
        let text = "Ça marche, très bien";
        let mut spans = vec![];
        for_each_token(text, |t, s, e| spans.push((t, &text[s..e])));
        assert_eq!(spans[0], ("ca".to_string(), "Ça"));
        assert_eq!(spans[2], ("tres".to_string(), "très"));
    }

    #[test]
    fn count_token() {
        let tokens = tokenize("hello how are you doing hello");
        let counts = count_individual_token(tokens);
        assert_eq!(counts["hello"], 2);
        assert_eq!(counts["how"], 1);
        assert_eq!(counts.len(), 5);
    }

    #[test]
    fn clean_text_drops_control_characters() {
        assert_eq!(clean_extracted_text("a\0\0b \u{1b}[2Jc"), "a b [2Jc");
    }

    #[test]
    fn clean_text_joins_hyphenation() {
        assert_eq!(
            clean_extracted_text("the informa-\n  tion is   here\n\nOK-\nDone"),
            "the information is here OK- Done"
        );
    }
}
