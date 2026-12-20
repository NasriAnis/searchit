# searchit documentation

searchit is a full-text search engine for local documents. It reads your PDF, HTML, TXT and Markdown files, builds an index of every page, and answers queries with the file **and page** to open, plus a snippet of the matching text. It can also rank whole **sections** or **chapters** instead of single pages.

| Page | What it covers |
|---|---|
| [Architecture](#architecture) (this page) | Overview, repository layout, how data flows |
| [Scanning](scanning.md) | How files are found, parsed in parallel, re-synced incrementally, and how chapters/sections are detected |
| [Index format](index-format.md) | What is stored on disk and why |
| [Search and ranking](search.md) | Tokenizing, BM25, coverage, proximity, phrases, snippets, page/section/chapter scopes |
| [Server and web UI](server.md) | HTTP routes, JSON API, security model |

---

# Architecture

searchit has two phases:

1. **Scan** (`searchit scan <dir>`) parses documents and writes one index file.
2. **Query** (`searchit search …` or the web UI from `searchit serve`) loads that file and ranks pages against the query.

The two phases only share the index file. A scan never talks to a running server; the server notices the file changed and reloads it.

```mermaid
flowchart LR
    subgraph scan["searchit scan"]
        A[walk directories] --> B{changed since<br/>last scan?}
        B -- no --> C[reuse stored page text]
        B -- yes --> D[worker pool:<br/>pdftotext / pdf-extract /<br/>html2text / read file]
        D --> E[clean text per page<br/>+ chapter/section headings<br/>qpdf outline or text]
        C --> F[build inverted index<br/>+ chapter/section units]
        E --> F
    end
    F --> G[(index.bin)]
    G --> H[searchit search]
    G --> I[searchit serve]
    I --> J[browser UI]
```

## Repository layout

```
searchit/
├── Cargo.toml
├── README.md               user-facing quick start
├── TODO.md
├── docs/                   you are here
├── templates/              web UI, embedded into the binary at compile time
│   ├── index.html          page + styles
│   └── index.js            search-as-you-type, renders results and snippets
└── src/
    ├── main.rs             CLI entry point: help / scan / search / structure / serve
    ├── config.rs           every tunable constant + index location + worker count
    ├── token.rs            tokenizer and text cleaning (shared by scan and search)
    ├── index.rs            Index data structure, build, load/save
    ├── search.rs           query parsing, BM25 ranking (page/section/chapter), re-ranking, snippets
    ├── structure.rs        chapters & sections: outline cleanup, text headings, page-range units
    ├── workers.rs          generic thread pool (spawn_worker_pool)
    ├── scanner/
    │   ├── scan.rs         scan command: walk, diff against old index, parse, build, save
    │   ├── wrappers.rs     per-format text extraction, qpdf outline, directory walk, scan help
    │   └── error_handling.rs   ScanError
    └── server/
        ├── serve.rs        HTTP loop, routes, in-memory index with hot reload
        └── wrappers.rs     response helpers, file serving, query-string parsing
```

## Module responsibilities

| Module | Depends on | Role |
|---|---|---|
| `token` | `unicode-normalization` | The **single** definition of what a word is. Indexing and querying both use it, so they always agree. |
| `index` | `token`, `bincode` | Owns the on-disk format. Builds the inverted index from extracted pages, and turns an old index back into extracted pages for incremental scans. |
| `structure` | `token` | Turns PDF outlines or text headings into chapter/section headings, and headings into *units* (page ranges). |
| `search` | `index`, `structure`, `token`, `config` | Pure function `search(&Index, query, limit, scope) -> SearchOutput`, plus `locate()` to describe a hit. No I/O, so it's easy to test and the CLI and server share it. |
| `workers` | std only | Generic job queue over N threads, with panic isolation. Knows nothing about PDFs. |
| `scanner` | `workers`, `index`, `token` | The `scan` command. |
| `server` | `search`, `index` | The `serve` command. |
| `main` | everything | Argument parsing and terminal output. |

## Key design decisions

- **Pages are the building block.** Every PDF page is its own document for ranking, and HTML/TXT/MD files count as a single page. That's what lets results say "page 148". Sections and chapters are ranges of pages, so they reuse the same page index: no second index is needed.
- **Scores are computed at query time, not at scan time.** The old design stored a precomputed tf-idf per word per page. That had to be recomputed for every page whenever any file was added, because idf depends on the whole collection. Now the index stores raw counts (term frequency, page length) and BM25 is computed per query, which takes milliseconds.
- **The index stores the page text.** That costs disk space, but it enables snippets, phrase matching, and re-indexing without re-parsing PDFs (parsing is ~95% of scan time).
- **One file, written atomically.** Easy to back up, move (`SEARCHIT_DB`) or delete, and never half-written.
- **Language-agnostic matching.** Accent folding and prefix matching instead of a stemmer, because the documents mix French and English. See [search.md](search.md#why-no-stemmer).

## Where things are stored

| What | Where |
|---|---|
| Index | `$SEARCHIT_DB`, else `$XDG_DATA_HOME/searchit/index.bin`, else `~/.local/share/searchit/index.bin` |
| Temporary file during save | same path with a `.tmp` extension |
| Web UI | inside the binary (`include_str!`) |

## Tunables

Everything you might want to adjust is in [`src/config.rs`](../src/config.rs):

| Constant | Default | Effect |
|---|---|---|
| `SERVING_IP_PORT` | `127.0.0.1:8000` | Address of the web UI |
| `TOP_RESULTS` | 10 | Default result count (CLI `-n`, API `n`) |
| `BM25_K1` | 1.2 | How much repeating a word helps before it saturates |
| `BM25_B` | 0.75 | Page length normalization (0 = none, 1 = full) |
| `PREFIX_MIN_LEN` | 4 | Minimum query word length for prefix matching |
| `PREFIX_MAX_EXTRA_CHARS` | 3 | Maximum extra characters a prefix match may have |
| `PREFIX_MATCH_WEIGHT` | 0.7 | Weight of a prefix match vs an exact match |
| `CANDIDATES_FOR_RERANK` | 200 | Pages re-ranked using their actual text |
| `UNIT_CANDIDATES_FOR_RERANK` | 60 | Sections/chapters re-ranked using their text |
| `PAGES_PER_UNIT_FOR_RERANK` | 5 | Best pages of each section/chapter read during that re-ranking |
| `PROXIMITY_WEIGHT` | 1.0 | Bonus when query words are adjacent: up to ×(1 + weight) |
| `TOC_PENALTY` | 0.3 | Multiplier for table-of-contents pages and for pages in chapters like "Index" or "Contents" |
| `SNIPPET_TOKENS` | 30 | Snippet length in words |

The number of scan workers is `config::workers()`, one per CPU core.

## Testing

```
cargo test
```

Tests sit next to the code they test (`#[cfg(test)]` modules). The ranking tests in `search.rs` use small hand-built indexes that reproduce real problems, such as "a table-of-contents page must not win" or "a page with all query words beats one that repeats a single word". When changing ranking, add a test of the same kind.
