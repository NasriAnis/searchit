# Search and ranking

Code: [`src/search.rs`](../src/search.rs), [`src/token.rs`](../src/token.rs)

`search::search(&index, query, limit)` is a pure function with no I/O. The CLI and the server both call it.

## 1. Tokenizing

The same tokenizer (`token::for_each_token`) is used when indexing and when querying, so both sides always agree on what a word is.

| Rule | Example |
|---|---|
| A word is a run of letters/digits; anything else splits | `x/y` → `x`, `y` · `l'oscillation` → `l`, `oscillation` |
| Lowercase | `Memory` → `memory` |
| Unicode NFKD, accents removed | `Généralités` → `generalites` |
| Ligatures expanded | `ﬁle` → `file` |
| A trailing `+`/`#` run that ends the word is kept | `C++` → `c++`, `C#` → `c#`, but `a+b` → `a`, `b` |

`for_each_token` also reports each token's **byte offsets in the original text**. That's how snippets highlight `Généralités` in the real text even though it matched `generalites`.

## 2. Parsing the query

`Query::parse` splits the input on `"`. Text inside quotes with more than one word becomes a **required phrase**.

```
input:     page "virtual memory" page
terms:     [page, virtual, memory]           distinct, in typing order
sequence:  [page, virtual, memory, page]     every word in order (used for proximity)
phrases:   [[virtual, memory]]
```

## 3. Expanding terms

For each query term, `expand` lists the index terms it matches and their weights:

- **exact match**, weight 1.0
- **prefix matches**, weight `PREFIX_MATCH_WEIGHT` (0.7), if the term is at least `PREFIX_MIN_LEN` (4) characters long:
  - a trailing `s` is removed first if the term is longer than 4 characters (`tables` → root `table`),
  - any index term starting with the root and at most `PREFIX_MAX_EXTRA_CHARS` (3) characters longer matches.

So `oscillation` finds `oscillations`, `tables` finds `table`, and `generalite` finds `generalites`. Short words like `tree` or `page` still expand (`trees`, `pages`), but words under 4 characters (`c`, `sql`, `the`) don't.

### Why no stemmer?

A stemmer (Porter/Snowball) reduces words to roots using rules for **one language**. The documents mix French and English, and an English stemmer mangles French words. Prefix matching with accent folding covers most plurals and inflections in both languages, and an exact match still outranks it.

## 4. BM25 scoring

For each page, BM25 adds up a score for each query term:

```
                              tf · (k1 + 1)
score += idf(t) · ─────────────────────────────────────
                  tf + k1 · (1 − b + b · len / avg_len)

idf(t) = ln(1 + (N − df + 0.5) / (df + 0.5))
```

| Symbol | Meaning |
|---|---|
| `tf` | occurrences of the term on the page (`Posting::tf`) |
| `len`, `avg_len` | tokens on the page / average over all pages |
| `N` | number of pages |
| `df` | pages containing the term (length of its posting list) |
| `k1` = 1.2 | saturation: the 10th occurrence of a word adds far less than the 1st |
| `b` = 0.75 | how strongly long pages are penalized |

**How it differs from the original tf-idf** (`tf / len × log(1 + N/df)`):

- Plain tf/len **divides** by page length. A "Table of contents" page with 3 words, one of them "table", got tf = 1/3 and beat every real page. BM25 only nudges the score by the page's length compared to the average.
- Plain tf grows without limit. BM25 saturates, so stuffing a word doesn't win.
- This idf is always positive and matches standard BM25.

When a query term has several expansions, a page gets the **best** one (`weight × idf(expansion) × tf part`), not the sum. That way a term can't count double just because it matched both `table` and `tables`.

## 5. Coverage

Pages containing more of the query's words should win:

```
coverage = (query terms matched on the page) / (query terms found anywhere in the index)
score   *= coverage²
```

For "binary search tree", a page with all three words keeps its full score, while a page with only "tree" (repeated 50 times) keeps 1/9. Terms that appear nowhere in the index (typos) are left out of the count, so one misspelled word doesn't zero out every result.

## 6. Re-ranking the top candidates

The index doesn't store word positions. Positions are only needed for the best candidates, so the top `CANDIDATES_FOR_RERANK` (200) pages are re-tokenized from their stored text:

- **Phrases:** a page without every quoted phrase is dropped.
- **Proximity:** count how many consecutive pairs of the query sequence appear next to each other, in order, on the page. `score *= 1 + PROXIMITY_WEIGHT × (pairs found / pairs total)`. A page with "binary search tree" verbatim gets ×2.
- **Table-of-contents penalty:** `looks_like_toc` counts dot leaders (`. .`, `...`, `…`). If they make up at least ~10% of the characters, `score *= TOC_PENALTY` (0.3). These pages contain every keyword of the book and otherwise match everything.

The results are sorted again and cut to `limit`.

## 7. Snippets

For each final hit, `snippet` slides a 30-word window (`SNIPPET_TOKENS`) over the page and keeps the one with the **most distinct query terms**, ties broken by the **most hits**. The window then shifts so the first hit sits about a quarter of the way in, which gives some context before it. The result is a list of `Fragment { text, hit }`, with `…` added when the window doesn't reach the start or end of the page. The CLI shows hits in bold yellow, and the web UI wraps them in `<mark>`.

## Output

```rust
SearchOutput {
    hits: Vec<Hit { page: u32, score: f64, snippet: Vec<Fragment> }>,
    matched_pages: usize,   // pages matching at least one term (before the phrase filter)
}
```

## Debugging a bad ranking

1. Run `searchit search -n 20 <query>` and look at the scores and snippets.
2. Snippets with no highlighted words mean the match came from a prefix expansion you didn't expect.
3. Add a test in `search.rs` that reproduces it with `index_of(&[...pages...])`, then adjust the constants in `config.rs` or the logic.

## Known limitations

- Phrases and proximity are only checked on the top 200 BM25 candidates, so a quoted phrase on a page outside that set is missed.
- No typo tolerance (fuzzy matching).
- No per-file result limit: one book can fill the top 10.
