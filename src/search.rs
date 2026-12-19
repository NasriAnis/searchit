//! Query evaluation.
//!
//! Ranking is BM25, the standard refinement of tf-idf:
//!
//!   score(page) = Σ_terms idf(t) · tf·(k1+1) / (tf + k1·(1 − b + b·len/avg_len))
//!
//! Compared to plain `tf/len · log(N/df)` it
//! - saturates term frequency (a word repeated 50 times is not 50x better),
//! - normalises page length softly (`b`), instead of dividing by it, so a
//!   3-word "Table of contents" page no longer beats a real page of content.
//!
//! On top of BM25:
//! - coverage: pages containing *all* query words beat pages repeating one,
//! - proximity: query words appearing next to each other (in order) get a boost,
//! - prefix expansion: `oscillation` also matches `oscillations` (weighted
//!   lower than an exact match), which works for French and English alike,
//! - `"quoted phrases"` must appear exactly.

use std::collections::{HashMap, HashSet};

use crate::config::{
    BM25_B, BM25_K1, CANDIDATES_FOR_RERANK, PREFIX_MATCH_WEIGHT, PREFIX_MAX_EXTRA_CHARS,
    PREFIX_MIN_LEN, PROXIMITY_WEIGHT, SNIPPET_TOKENS, TOC_PENALTY,
};
use crate::index::Index;
use crate::token;

#[derive(Debug, Default, PartialEq)]
pub struct Query {
    /// Distinct terms, in the order they were typed.
    pub terms: Vec<String>,
    /// All terms in order (with duplicates), used for proximity.
    pub sequence: Vec<String>,
    /// Quoted phrases, which must appear verbatim (after normalisation).
    pub phrases: Vec<Vec<String>>,
}

impl Query {
    pub fn parse(input: &str) -> Query {
        let mut q = Query::default();
        for (i, part) in input.split('"').enumerate() {
            let toks = token::tokenize(part);
            // odd parts are inside quotes
            if i % 2 == 1 && toks.len() > 1 {
                q.phrases.push(toks.clone());
            }
            q.sequence.extend(toks);
        }
        let mut seen = HashSet::new();
        for t in &q.sequence {
            if seen.insert(t.clone()) {
                q.terms.push(t.clone());
            }
        }
        q
    }
}

/// A piece of snippet text; `hit` is true for words matching the query.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Fragment {
    pub text: String,
    pub hit: bool,
}

#[derive(Debug, Clone)]
pub struct Hit {
    pub page: u32,
    pub score: f64,
    pub snippet: Vec<Fragment>,
}

#[derive(Debug, Default)]
pub struct SearchOutput {
    pub hits: Vec<Hit>,
    /// Number of pages that matched at least one term.
    pub matched_pages: usize,
}

pub fn idf(n_pages: f64, df: f64) -> f64 {
    (1.0 + (n_pages - df + 0.5) / (df + 0.5)).ln()
}

pub fn bm25_tf(tf: f64, len: f64, avg_len: f64) -> f64 {
    let norm = if avg_len > 0.0 { len / avg_len } else { 1.0 };
    tf * (BM25_K1 + 1.0) / (tf + BM25_K1 * (1.0 - BM25_B + BM25_B * norm))
}

/// For each query term, the index terms it matches and with what weight.
fn expand(index: &Index, query: &Query) -> Vec<Vec<(usize, f64)>> {
    query
        .terms
        .iter()
        .map(|q| {
            let mut out = Vec::new();
            let exact = index.term_id(q);
            if let Some(id) = exact {
                out.push((id, 1.0));
            }
            let qlen = q.chars().count();
            if qlen >= PREFIX_MIN_LEN {
                // "tables" -> also look for "table*"
                let root = if qlen > PREFIX_MIN_LEN && q.ends_with('s') {
                    &q[..q.len() - 1]
                } else {
                    q.as_str()
                };
                let max_len = root.chars().count() + PREFIX_MAX_EXTRA_CHARS;
                for id in index.terms_with_prefix(root) {
                    if Some(id) != exact && index.terms[id].chars().count() <= max_len {
                        out.push((id, PREFIX_MATCH_WEIGHT));
                    }
                }
            }
            out
        })
        .collect()
}

pub fn search(index: &Index, input: &str, limit: usize) -> SearchOutput {
    let query = Query::parse(input);
    if query.terms.is_empty() || index.pages.is_empty() {
        return SearchOutput::default();
    }
    let expansions = expand(index, &query);
    let n = index.pages.len() as f64;
    let avg = index.avg_page_len;

    // page -> (bm25 sum, number of distinct query terms matched)
    let mut acc: HashMap<u32, (f64, u32)> = HashMap::new();
    let mut active_terms = 0u32;
    for exps in &expansions {
        if exps.is_empty() {
            continue; // typo / unknown word: don't let it zero out every page
        }
        active_terms += 1;
        // best contribution of this query term on each page
        let mut best: HashMap<u32, f64> = HashMap::new();
        for &(tid, weight) in exps {
            let postings = &index.postings[tid];
            let w = weight * idf(n, postings.len() as f64);
            for p in postings {
                let len = index.pages[p.page as usize].len as f64;
                let s = w * bm25_tf(p.tf as f64, len, avg);
                let e = best.entry(p.page).or_insert(0.0);
                if s > *e {
                    *e = s;
                }
            }
        }
        for (page, s) in best {
            let e = acc.entry(page).or_insert((0.0, 0));
            e.0 += s;
            e.1 += 1;
        }
    }
    if active_terms == 0 {
        return SearchOutput::default();
    }

    let mut scored: Vec<(u32, f64)> = acc
        .into_iter()
        .map(|(page, (s, matched))| {
            let coverage = matched as f64 / active_terms as f64;
            (page, s * coverage * coverage)
        })
        .collect();
    let matched_pages = scored.len();
    sort_desc(&mut scored);
    scored.truncate(CANDIDATES_FOR_RERANK.max(limit));

    // Re-rank the best candidates by looking at the actual text: phrases and
    // proximity need word positions, which the index does not store.
    let matcher = TermMatcher::new(index, &query, &expansions);
    let mut hits: Vec<Hit> = Vec::with_capacity(scored.len());
    for (page, score) in scored {
        let text = &index.pages[page as usize].text;
        let toks = matcher.tokens(text);
        let seq: Vec<&str> = toks.iter().map(|t| t.norm.as_str()).collect();

        if !query.phrases.iter().all(|ph| contains_phrase(&seq, ph)) {
            continue;
        }
        let bonus = 1.0 + PROXIMITY_WEIGHT * proximity(&toks, query.sequence.len());
        let penalty = if looks_like_toc(text) {
            TOC_PENALTY
        } else {
            1.0
        };
        hits.push(Hit {
            page,
            score: score * bonus * penalty,
            snippet: Vec::new(),
        });
    }
    hits.sort_by(|a, b| b.score.total_cmp(&a.score));
    hits.truncate(limit);

    for h in &mut hits {
        let text = &index.pages[h.page as usize].text;
        h.snippet = snippet(text, &matcher.tokens(text), SNIPPET_TOKENS);
    }

    SearchOutput {
        hits,
        matched_pages,
    }
}

fn sort_desc(v: &mut [(u32, f64)]) {
    v.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
}

struct Tok {
    norm: String,
    start: usize,
    end: usize,
    /// Which query terms (by position in `Query::sequence`) this word matches.
    seq_positions: Vec<usize>,
}

/// Knows which page words count as a hit for which query term.
struct TermMatcher {
    word_to_seq: HashMap<String, Vec<usize>>,
}

impl TermMatcher {
    fn new(index: &Index, query: &Query, expansions: &[Vec<(usize, f64)>]) -> TermMatcher {
        let mut word_to_seq: HashMap<String, Vec<usize>> = HashMap::new();
        for (ti, term) in query.terms.iter().enumerate() {
            let mut words: Vec<&str> = vec![term.as_str()];
            words.extend(
                expansions[ti]
                    .iter()
                    .map(|&(id, _)| index.terms[id].as_str()),
            );
            for (si, s) in query.sequence.iter().enumerate() {
                if s == term {
                    for w in &words {
                        word_to_seq.entry(w.to_string()).or_default().push(si);
                    }
                }
            }
        }
        for v in word_to_seq.values_mut() {
            v.sort_unstable();
            v.dedup();
        }
        TermMatcher { word_to_seq }
    }

    fn tokens(&self, text: &str) -> Vec<Tok> {
        let mut out = Vec::new();
        token::for_each_token(text, |norm, start, end| {
            let seq_positions = self.word_to_seq.get(&norm).cloned().unwrap_or_default();
            out.push(Tok {
                norm,
                start,
                end,
                seq_positions,
            });
        });
        out
    }
}

fn contains_phrase(seq: &[&str], phrase: &[String]) -> bool {
    phrase.is_empty()
        || seq
            .windows(phrase.len())
            .any(|w| w.iter().zip(phrase).all(|(a, b)| *a == b))
}

/// Tables of contents (and similar index pages) contain every keyword of
/// the book packed together, so they match everything. pdftotext renders
/// their dot leaders as ". . . . ." - a page full of those is not content.
fn looks_like_toc(text: &str) -> bool {
    let total = text.chars().count();
    if total == 0 {
        return false;
    }
    let dots =
        text.matches(". .").count() + text.matches("…").count() * 2 + text.matches("...").count();
    dots * 2 * 100 / total >= 10
}

/// Fraction of consecutive query-word pairs (q[i], q[i+1]) that appear
/// right next to each other, in order, somewhere on the page.
fn proximity(toks: &[Tok], seq_len: usize) -> f64 {
    if seq_len < 2 {
        return 0.0;
    }
    let mut found = vec![false; seq_len - 1];
    for w in toks.windows(2) {
        for &i in &w[0].seq_positions {
            if i + 1 < seq_len && w[1].seq_positions.contains(&(i + 1)) {
                found[i] = true;
            }
        }
    }
    found.iter().filter(|&&f| f).count() as f64 / (seq_len - 1) as f64
}

/// Picks the window of `width` words with the most distinct query terms (then
/// the most hits) and returns it as text fragments with hits marked.
fn snippet(text: &str, toks: &[Tok], width: usize) -> Vec<Fragment> {
    if toks.is_empty() {
        return Vec::new();
    }
    let width = width.min(toks.len());
    let mut best_start = 0;
    let mut best_key = (0usize, 0usize);
    for start in 0..=toks.len() - width {
        let window = &toks[start..start + width];
        let mut distinct: HashSet<usize> = HashSet::new();
        let mut hits = 0;
        for t in window {
            if !t.seq_positions.is_empty() {
                hits += 1;
                distinct.extend(t.seq_positions.iter().copied());
            }
        }
        let key = (distinct.len(), hits);
        if key > best_key {
            best_key = key;
            best_start = start;
        }
    }
    // Start the window slightly before the first hit so it has some context.
    if let Some(first) = toks[best_start..best_start + width]
        .iter()
        .position(|t| !t.seq_positions.is_empty())
    {
        let shift = first.saturating_sub(width / 4);
        best_start = (best_start + shift).min(toks.len() - width);
    }
    let window = &toks[best_start..best_start + width];

    let mut frags = Vec::new();
    let mut push = |text: String, hit: bool| {
        if text.is_empty() {
            return;
        }
        match frags.last_mut() {
            Some(Fragment { text: t, hit: h }) if *h == hit => t.push_str(&text),
            _ => frags.push(Fragment { text, hit }),
        }
    };
    if best_start > 0 {
        push("… ".to_string(), false);
    }
    let mut cursor = window[0].start;
    for t in window {
        push(text[cursor..t.start].to_string(), false);
        push(
            text[t.start..t.end].to_string(),
            !t.seq_positions.is_empty(),
        );
        cursor = t.end;
    }
    if best_start + width < toks.len() {
        push(" …".to_string(), false);
    }
    frags
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{ExtractedFile, FileEntry, FileStamp, Kind};
    use std::path::PathBuf;

    fn index_of(pages: &[&str]) -> Index {
        let ex = ExtractedFile {
            entry: FileEntry {
                path: PathBuf::from("f"),
                kind: Kind::Txt,
                stamp: FileStamp {
                    size: 0,
                    mtime_ns: 0,
                },
            },
            pages: pages
                .iter()
                .enumerate()
                .map(|(i, t)| (i as u32 + 1, t.to_string()))
                .collect(),
        };
        Index::build(vec![], vec![ex], 2)
    }

    fn filler(n: usize) -> String {
        (0..n).map(|i| format!("w{i} ")).collect()
    }

    #[test]
    fn parse_query_with_phrase() {
        let q = Query::parse(r#"Page "virtual memory" page"#);
        assert_eq!(q.terms, vec!["page", "virtual", "memory"]);
        assert_eq!(q.sequence, vec!["page", "virtual", "memory", "page"]);
        assert_eq!(
            q.phrases,
            vec![vec!["virtual".to_string(), "memory".to_string()]]
        );
    }

    #[test]
    fn idf_is_positive_and_decreasing() {
        assert!(idf(100.0, 100.0) > 0.0);
        assert!(idf(100.0, 1.0) > idf(100.0, 10.0));
    }

    #[test]
    fn bm25_saturates() {
        let one = bm25_tf(1.0, 100.0, 100.0);
        let fifty = bm25_tf(50.0, 100.0, 100.0);
        assert!(fifty > one && fifty < one * 3.0);
    }

    #[test]
    fn short_page_does_not_win_by_length_alone() {
        // the old tf/len scoring ranked "table of contents" first
        let real = format!(
            "the page table maps virtual memory to physical memory {}",
            filler(80)
        );
        let idx = index_of(&["table of contents", &real, &filler(50)]);
        let out = search(&idx, "virtual memory page table", 10);
        assert_eq!(out.hits[0].page, 1);
    }

    #[test]
    fn all_terms_beat_one_repeated_term() {
        let idx = index_of(&[
            &format!("tree tree tree tree tree {}", filler(20)),
            &format!("a binary search tree is a tree {}", filler(20)),
            &filler(30),
        ]);
        let out = search(&idx, "binary search tree", 10);
        assert_eq!(out.hits[0].page, 1);
    }

    #[test]
    fn prefix_and_accents() {
        let idx = index_of(&["Généralités sur les oscillations", "rien", "autre chose"]);
        let out = search(&idx, "generalite oscillation", 10);
        assert_eq!(out.hits.len(), 1);
        let hits: Vec<_> = out.hits[0]
            .snippet
            .iter()
            .filter(|f| f.hit)
            .map(|f| f.text.as_str())
            .collect();
        assert_eq!(hits, vec!["Généralités", "oscillations"]);
    }

    #[test]
    fn quoted_phrase_is_required() {
        let idx = index_of(&["memory is virtual", "virtual memory here", "nothing"]);
        let out = search(&idx, "\"virtual memory\"", 10);
        assert_eq!(out.hits.len(), 1);
        assert_eq!(out.hits[0].page, 1);
    }

    #[test]
    fn toc_pages_are_penalised() {
        let toc = "1. Virtual memory . . . . . . . . . . . . . . . . . 12 2. Page tables . . . . . . . . . . . . . . . . . . . . . . 14";
        assert!(looks_like_toc(toc));
        assert!(!looks_like_toc(
            "The page table maps virtual memory. It is fast... sometimes."
        ));
        let body = format!("a page table maps virtual memory addresses {}", filler(40));
        let idx = index_of(&[toc, &body, &filler(30)]);
        assert_eq!(
            search(&idx, "virtual memory page table", 10).hits[0].page,
            1
        );
    }

    #[test]
    fn unknown_word_does_not_kill_results() {
        let idx = index_of(&["linked list", "array", "hash"]);
        assert_eq!(search(&idx, "linked xqzzyw", 10).hits.len(), 1);
    }

    #[test]
    fn snippet_is_centered_on_hits() {
        let text = format!("{} needle here {}", filler(100), filler(100));
        let idx = index_of(&[&text, "x", "y"]);
        let out = search(&idx, "needle", 10);
        let snip = &out.hits[0].snippet;
        assert!(snip.iter().any(|f| f.hit && f.text == "needle"));
        assert!(snip.first().unwrap().text.starts_with('…'));
    }
}
