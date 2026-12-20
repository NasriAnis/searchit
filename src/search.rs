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
    BM25_B, BM25_K1, CANDIDATES_FOR_RERANK, PAGES_PER_UNIT_FOR_RERANK, PREFIX_MATCH_WEIGHT,
    PREFIX_MAX_EXTRA_CHARS, PREFIX_MIN_LEN, PROXIMITY_WEIGHT, SNIPPET_TOKENS, TOC_PENALTY,
    UNIT_CANDIDATES_FOR_RERANK,
};
use crate::index::{FileEntry, Index};
use crate::structure;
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

/// What one result is: a page, a section or a chapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scope {
    #[default]
    Page,
    Section,
    Chapter,
}

impl Scope {
    pub fn parse(s: &str) -> Option<Scope> {
        match s.to_ascii_lowercase().as_str() {
            "page" | "pages" | "p" => Some(Scope::Page),
            "section" | "sections" | "s" => Some(Scope::Section),
            "chapter" | "chapters" | "c" => Some(Scope::Chapter),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Scope::Page => "page",
            Scope::Section => "section",
            Scope::Chapter => "chapter",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Hit {
    /// Page id for `Scope::Page`, otherwise the unit id in
    /// `Index::sections` / `Index::chapters`.
    pub unit: u32,
    /// Page id of the best matching page inside the unit (= `unit` for pages).
    pub best_page: u32,
    pub score: f64,
    /// Snippet taken from `best_page`.
    pub snippet: Vec<Fragment>,
    /// How many pages of the unit match at least one query term.
    pub matched_pages: u32,
}

#[derive(Debug, Default)]
pub struct SearchOutput {
    pub hits: Vec<Hit>,
    /// Number of units (pages, sections or chapters) matching at least one term.
    pub matched: usize,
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

/// score and number of distinct query terms matched, per page or unit
type Acc = HashMap<u32, (f64, u32)>;

/// BM25 over one level: `unit_of` maps a page to its unit, `unit_len` gives
/// a unit's length. For pages both are the identity / page length.
fn bm25_level(
    index: &Index,
    expansions: &[Vec<(usize, f64)>],
    n_units: usize,
    avg_len: f64,
    unit_of: impl Fn(u32) -> u32,
    unit_len: impl Fn(u32) -> f64,
) -> Acc {
    let n = n_units as f64;
    let mut acc: Acc = HashMap::new();
    for exps in expansions {
        // best contribution of this query term in each unit
        let mut best: HashMap<u32, f64> = HashMap::new();
        for &(tid, weight) in exps {
            // a unit's tf is the sum over its pages
            let mut tf: HashMap<u32, u32> = HashMap::new();
            for p in &index.postings[tid] {
                *tf.entry(unit_of(p.page)).or_insert(0) += p.tf;
            }
            let w = weight * idf(n, tf.len() as f64);
            for (u, tf) in tf {
                let s = w * bm25_tf(tf as f64, unit_len(u), avg_len);
                let e = best.entry(u).or_insert(0.0);
                if s > *e {
                    *e = s;
                }
            }
        }
        for (u, s) in best {
            let e = acc.entry(u).or_insert((0.0, 0));
            e.0 += s;
            e.1 += 1;
        }
    }
    acc
}

/// Pages containing all query words beat pages repeating one of them.
fn with_coverage(acc: &Acc, active_terms: u32) -> Vec<(u32, f64)> {
    acc.iter()
        .map(|(&u, &(s, matched))| {
            let coverage = matched as f64 / active_terms as f64;
            (u, s * coverage * coverage)
        })
        .collect()
}

pub fn search(index: &Index, input: &str, limit: usize, scope: Scope) -> SearchOutput {
    let query = Query::parse(input);
    if query.terms.is_empty() || index.pages.is_empty() {
        return SearchOutput::default();
    }
    // one entry per query term, aligned with `query.terms`
    let all_expansions = expand(index, &query);
    let expansions: Vec<Vec<(usize, f64)>> = all_expansions
        .iter()
        .filter(|e| !e.is_empty()) // typo / unknown word: don't let it zero out every page
        .cloned()
        .collect();
    if expansions.is_empty() {
        return SearchOutput::default();
    }
    let active_terms = expansions.len() as u32;

    // Page-level scores are always needed: in page mode they are the result,
    // otherwise they pick the best page (snippet, link) inside a unit.
    let page_acc = bm25_level(
        index,
        &expansions,
        index.pages.len(),
        index.avg_page_len,
        |p| p,
        |p| index.pages[p as usize].len as f64,
    );
    let page_scores: HashMap<u32, f64> =
        with_coverage(&page_acc, active_terms).into_iter().collect();

    let units = match scope {
        Scope::Page => None,
        Scope::Section => Some(&index.sections),
        Scope::Chapter => Some(&index.chapters),
    };
    let mut scored = match units {
        None => page_scores.iter().map(|(&p, &s)| (p, s)).collect(),
        Some(units) => {
            let acc = bm25_level(
                index,
                &expansions,
                units.units.len(),
                units.avg_len,
                |p| units.page_to_unit[p as usize],
                |u| units.units[u as usize].len as f64,
            );
            with_coverage(&acc, active_terms)
        }
    };
    let matched = scored.len();
    sort_desc(&mut scored);
    let (candidates, pages_per_unit) = match units {
        None => (CANDIDATES_FOR_RERANK, 1),
        Some(_) => (UNIT_CANDIDATES_FOR_RERANK, PAGES_PER_UNIT_FOR_RERANK),
    };
    scored.truncate(candidates.max(limit));

    // Matching pages of each candidate unit, best first.
    let slot: HashMap<u32, usize> = scored
        .iter()
        .enumerate()
        .map(|(i, &(u, _))| (u, i))
        .collect();
    let mut unit_pages: Vec<Vec<(u32, f64)>> = vec![Vec::new(); scored.len()];
    for (&p, &s) in &page_scores {
        let u = units.map_or(p, |units| units.page_to_unit[p as usize]);
        if let Some(&i) = slot.get(&u) {
            unit_pages[i].push((p, s));
        }
    }

    // Re-rank by looking at the actual text of the best pages: phrases and
    // proximity need word positions, which the index does not store.
    let matcher = TermMatcher::new(index, &query, &all_expansions);
    let mut hits: Vec<Hit> = Vec::with_capacity(scored.len());
    for ((unit, score), mut pages) in scored.into_iter().zip(unit_pages) {
        let matched_pages = pages.len() as u32;
        sort_desc(&mut pages);
        let mut best: Option<(u32, f64)> = None;
        let mut best_proximity: f64 = 0.0;
        let mut all_toc = true;
        for &(page, page_score) in pages.iter().take(pages_per_unit) {
            let text = &index.pages[page as usize].text;
            let toks = matcher.tokens(text);
            let seq: Vec<&str> = toks.iter().map(|t| t.norm.as_str()).collect();
            if !query.phrases.iter().all(|ph| contains_phrase(&seq, ph)) {
                continue;
            }
            let prox = proximity(&toks, query.sequence.len());
            let toc = looks_like_toc(text) || in_pointer_chapter(index, page);
            all_toc &= toc;
            best_proximity = best_proximity.max(prox);
            let adjusted =
                page_score * (1.0 + PROXIMITY_WEIGHT * prox) * if toc { TOC_PENALTY } else { 1.0 };
            if best.is_none_or(|(_, s)| adjusted > s) {
                best = Some((page, adjusted));
            }
        }
        // no examined page contains the required phrases
        let Some((best_page, _)) = best else { continue };
        let penalty = if all_toc { TOC_PENALTY } else { 1.0 };
        hits.push(Hit {
            unit,
            best_page,
            score: score * (1.0 + PROXIMITY_WEIGHT * best_proximity) * penalty,
            snippet: Vec::new(),
            matched_pages,
        });
    }
    hits.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.unit.cmp(&b.unit)));
    hits.truncate(limit);

    for h in &mut hits {
        let text = &index.pages[h.best_page as usize].text;
        h.snippet = snippet(text, &matcher.tokens(text), SNIPPET_TOKENS);
    }

    SearchOutput { hits, matched }
}

/// Where a hit is, in human terms.
pub struct Located<'a> {
    pub file_id: u32,
    pub file: &'a FileEntry,
    /// Chapter/section title; empty for page results and for whole
    /// documents without detected structure.
    pub title: &'a str,
    /// 1-based page numbers.
    pub first_page: u32,
    pub last_page: u32,
    pub best_page: u32,
}

impl Located<'_> {
    pub fn file_name(&self) -> String {
        self.file
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

pub fn locate<'a>(index: &'a Index, scope: Scope, hit: &Hit) -> Located<'a> {
    let best = &index.pages[hit.best_page as usize];
    let (title, first, last) = match scope {
        Scope::Page => ("", best.number, best.number),
        Scope::Section | Scope::Chapter => {
            let units = if scope == Scope::Section {
                &index.sections
            } else {
                &index.chapters
            };
            let u = &units.units[hit.unit as usize];
            (
                u.title.as_str(),
                index.pages[u.first_page as usize].number,
                index.pages[u.last_page as usize].number,
            )
        }
    };
    Located {
        file_id: best.file,
        file: &index.files[best.file as usize],
        title,
        first_page: first,
        last_page: last,
        best_page: best.number,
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

/// True if the page belongs to a chapter like "Index" or "Contents".
fn in_pointer_chapter(index: &Index, page: u32) -> bool {
    let ch = &index.chapters;
    ch.page_to_unit
        .get(page as usize)
        .is_some_and(|&u| structure::is_pointer_title(&ch.units[u as usize].title))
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
                headings: vec![],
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
        let out = search(&idx, "virtual memory page table", 10, Scope::Page);
        assert_eq!(out.hits[0].unit, 1);
    }

    #[test]
    fn all_terms_beat_one_repeated_term() {
        let idx = index_of(&[
            &format!("tree tree tree tree tree {}", filler(20)),
            &format!("a binary search tree is a tree {}", filler(20)),
            &filler(30),
        ]);
        let out = search(&idx, "binary search tree", 10, Scope::Page);
        assert_eq!(out.hits[0].unit, 1);
    }

    #[test]
    fn prefix_and_accents() {
        let idx = index_of(&["Généralités sur les oscillations", "rien", "autre chose"]);
        let out = search(&idx, "generalite oscillation", 10, Scope::Page);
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
        let out = search(&idx, "\"virtual memory\"", 10, Scope::Page);
        assert_eq!(out.hits.len(), 1);
        assert_eq!(out.hits[0].unit, 1);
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
            search(&idx, "virtual memory page table", 10, Scope::Page).hits[0].unit,
            1
        );
    }

    fn book(pages: &[&str], headings: Vec<crate::structure::Heading>) -> Index {
        let ex = ExtractedFile {
            entry: FileEntry {
                path: PathBuf::from("book.pdf"),
                kind: Kind::Pdf,
                stamp: FileStamp {
                    size: 0,
                    mtime_ns: 0,
                },
                headings,
            },
            pages: pages
                .iter()
                .enumerate()
                .map(|(i, t)| (i as u32 + 1, t.to_string()))
                .collect(),
        };
        Index::build(vec![], vec![ex], 2)
    }

    fn heading(
        level: crate::structure::Level,
        title: &str,
        page: u32,
    ) -> crate::structure::Heading {
        crate::structure::Heading {
            level,
            title: title.to_string(),
            page,
        }
    }

    #[test]
    fn chapter_scope_ranks_whole_chapters() {
        use crate::structure::Level::{Chapter, Section};
        let pages = [
            // chapter "Memory": the topic over three pages
            format!("paging and memory {}", filler(40)),
            format!("virtual memory memory pages {}", filler(40)),
            format!("memory allocation {}", filler(40)),
            // chapter "Disks": a single passing mention
            format!("disks are slow unlike memory {}", filler(40)),
            filler(45),
            filler(45),
        ];
        let refs: Vec<&str> = pages.iter().map(String::as_str).collect();
        let idx = book(
            &refs,
            vec![
                heading(Chapter, "Memory", 1),
                heading(Section, "Virtual", 2),
                heading(Chapter, "Disks", 4),
            ],
        );

        let out = search(&idx, "memory", 10, Scope::Chapter);
        assert_eq!(out.matched, 2);
        let top = &out.hits[0];
        let loc = locate(&idx, Scope::Chapter, top);
        assert_eq!(loc.title, "Memory");
        assert_eq!((loc.first_page, loc.last_page), (1, 3));
        assert_eq!(top.matched_pages, 3);
        assert_eq!(loc.best_page, 2, "the page mentioning memory twice");
        assert!(top.snippet.iter().any(|f| f.hit));

        let out = search(&idx, "memory", 10, Scope::Section);
        let titles: Vec<_> = out
            .hits
            .iter()
            .map(|h| locate(&idx, Scope::Section, h).title)
            .collect();
        assert_eq!(titles[0], "Memory › Virtual");
        assert_eq!(titles.len(), 3);
    }

    #[test]
    fn phrase_filter_applies_to_units() {
        use crate::structure::Level::Chapter;
        let idx = book(
            &[
                "memory is virtual",
                "nothing here",
                "virtual memory",
                "more",
            ],
            vec![heading(Chapter, "A", 1), heading(Chapter, "B", 3)],
        );
        let out = search(&idx, "\"virtual memory\"", 10, Scope::Chapter);
        assert_eq!(out.hits.len(), 1);
        assert_eq!(locate(&idx, Scope::Chapter, &out.hits[0]).title, "B");
    }

    #[test]
    fn index_chapter_pages_are_penalised() {
        use crate::structure::Level::Chapter;
        let idx = book(
            &[
                &format!("b-tree splits happen when a node is full {}", filler(40)),
                "b-tree, 12 split, 12 node, 12 b-tree split, 13",
            ],
            vec![heading(Chapter, "B-Trees", 1), heading(Chapter, "Index", 2)],
        );
        let out = search(&idx, "b-tree node split", 10, Scope::Page);
        assert_eq!(out.hits[0].unit, 0);
    }

    #[test]
    fn unknown_word_does_not_kill_results() {
        let idx = index_of(&["linked list", "array", "hash"]);
        assert_eq!(search(&idx, "linked xqzzyw", 10, Scope::Page).hits.len(), 1);
    }

    #[test]
    fn snippet_is_centered_on_hits() {
        let text = format!("{} needle here {}", filler(100), filler(100));
        let idx = index_of(&[&text, "x", "y"]);
        let out = search(&idx, "needle", 10, Scope::Page);
        let snip = &out.hits[0].snippet;
        assert!(snip.iter().any(|f| f.hit && f.text == "needle"));
        assert!(snip.first().unwrap().text.starts_with('…'));
    }
}
