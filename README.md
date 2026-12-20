# Welcome to searchit
searchit is a local search engine for your documents (PDF, HTML, TXT, Markdown). Type a query and it tells you which file **and which page** to open, with a snippet showing the match.

# Disclaimer
I started building this project completely by hand, then after some times I stopped maintaining so i decided to just dump everything and get claude code continue implementing what i was planing to do. Even if I'am against these kind of "vibe" development, I'am pretty happy with the result.

# Usage

### 1- Build
```
cargo build --release
```
Optional but recommended:
- poppler (`pdftotext`): about 10x faster than the built-in PDF parser, and reads many PDFs that the built-in parser rejects.
- `qpdf`: reads PDF bookmarks, which gives the best chapters and sections for searching by chapter or section. Without it, chapters and sections are detected from the text only.

### 2- Index your folders
```
searchit scan ~/Books ~/Downloads     # index these folders
searchit scan                         # re-sync the same folders later
```
Re-syncing only parses new or modified files, and files you deleted are dropped from the index.

### 3- Search in the terminal
```
searchit search binary search tree
searchit search -n 20 "virtual memory" paging
searchit search -s chapter page fault handler    # rank whole chapters
searchit search -s section oscillations amorties # rank sections / exercises
```

### Search by page, section or chapter
- **page** (default): the single best pages.
- **section**: sections of a book, or exercises of a TD sheet ("Exercice 3").
- **chapter**: whole chapters, so a chapter that covers your topic over 20 pages beats one that mentions it once.

Chapters and sections come from the PDF's bookmarks when it has meaningful ones. Otherwise they come from headings in the text, such as `Chapitre 2`, `Chap.2 :`, `Exercice 3` or `Partie II`. A document with no detected structure counts as one whole unit. To see what was detected for a file:
```
searchit structure "Database Internals"
```

### 4- Or use the web UI
```
searchit serve        # http://127.0.0.1:8000
```
The server keeps the index in memory and reloads it automatically after a `scan`. The Page / Section / Chapter switch under the search box picks the scope.

The index is stored in `~/.local/share/searchit/index.bin`. Set `SEARCHIT_DB=/some/file` to change that.

# How search works
- **Tokenizing:** text is split on anything that isn't a letter or digit, lowercased, with accents removed and ligatures expanded. So `Généralités` matches `generalites` and the `ﬁ` glyph in PDFs becomes `fi`. Words hyphenated across lines are joined back together.
- **Ranking:** [BM25](https://en.wikipedia.org/wiki/Okapi_BM25), the standard refinement of [tf-idf](https://en.wikipedia.org/wiki/Tf%E2%80%93idf). Repeating a word many times only helps up to a point, and page length is normalized gently. That way a 3-word "Table of contents" page can't outrank a real page of content.
- On top of BM25:
  - pages containing **all** query words rank higher,
  - query words that appear **next to each other**, in order, boost the page,
  - table-of-contents pages are down-ranked,
  - `oscillation` also matches `oscillations`, `table` also matches `tables`, and so on, at a lower weight than an exact match,
  - `"quoted phrases"` must appear exactly.

The tuning constants are in `src/config.rs`.

# Documentation
See [`docs/`](docs/README.md) for how everything works and is laid out: architecture, scanning, index format, ranking and the server API.
