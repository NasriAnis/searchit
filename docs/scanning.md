# Scanning

Code: [`src/scanner/scan.rs`](../src/scanner/scan.rs), [`src/scanner/wrappers.rs`](../src/scanner/wrappers.rs), [`src/workers.rs`](../src/workers.rs)

```
searchit scan ~/Books ~/Downloads   # index these (replaces the saved list of folders)
searchit scan                       # re-sync the saved folders
```

## Steps

`scanner::scan::run` does, in order:

1. **Load the previous index** if there is one. It serves two purposes: it remembers which folders were scanned (`roots`), and it caches the text of every file already parsed. If the file is missing, scanning starts from scratch. If it's unreadable or from another version, a warning is printed and it's rebuilt.
2. **Decide the roots.** Paths given on the command line are canonicalized (made absolute) and replace the saved list. With no paths, the saved roots are reused. A root can also be a single file.
3. **Walk the roots** (`wrappers::recursive_read_directory`):
   - symlinks are skipped (no loops, no duplicates),
   - hidden files and folders (names starting with `.`) are skipped,
   - files are kept if `Kind::from_path` recognizes the extension: `pdf`, `html`/`htm`, `txt`/`md`.
4. **Diff against the cache.** Each file's `FileStamp` (size + modification time in nanoseconds) is compared with the stored one:
   - same stamp and type: the stored pages are reused, no parsing,
   - otherwise the file becomes a parse job,
   - files left in the cache that weren't found on disk were deleted and are dropped.
5. **Parse the jobs in parallel** (details below).
6. **Build the index** from the reused and new files (`Index::build`, see [index-format.md](index-format.md#building)).
7. **Save atomically**: write `index.tmp`, then rename it over `index.bin`.

Files that fail to parse are reported but not stored, so the next scan retries them.

## Text extraction

`wrappers::extract(path, kind, stamp, use_pdftotext)` returns an `ExtractedFile`: the file's identity plus a list of `(page number, text)`.

| Kind | How the text is obtained | Pages |
|---|---|---|
| PDF | `pdftotext -q -enc UTF-8 <file> -` if installed, split on form feeds (`\f`). Falls back to the `pdf-extract` crate if `pdftotext` is missing or fails on that file. | one per PDF page |
| HTML | `html2text` with a huge line width (so it doesn't wrap) | 1 |
| TXT / MD | read as UTF-8, invalid bytes replaced | 1 |

**Why `pdftotext`?** On a 22-PDF test set it took 5s against 57s for `pdf-extract`, and it read 6 PDFs that `pdf-extract` rejected with `InvalidTrailer`. It's poppler's command-line tool: it only extracts text, runs no PDF JavaScript and touches no network. It runs as a separate process, so a crash on one file only fails that file. `pdf-extract` panics on some malformed files, and those panics are caught and turned into errors.

PDFs also get their **chapters and sections** at this point, see [below](#chapters-and-sections).

Every page then goes through `token::clean_extracted_text`:

- **rejoins hyphenated words**: `informa-⏎tion` becomes `information`, when there's a lowercase letter before the hyphen and after the line break,
- **collapses whitespace** to single spaces, which makes the stored text smaller and snippets cleaner,
- **turns control characters into spaces** (NUL bytes, terminal escape sequences), so they never reach the terminal or the web UI.

Empty pages (scanned images with no text layer) are dropped. Page numbers stay correct because each page keeps its own number.

## Chapters and sections

Code: [`src/structure.rs`](../src/structure.rs). Each PDF gets a list of headings (`level`: chapter or section, `title`, start `page`), stored in its `FileEntry`. HTML/TXT/MD files are a single page, so they get none.

### 1. From the PDF outline (bookmarks)

If `qpdf` is installed, `qpdf --json=2 --json-key=outlines` returns every bookmark with its depth and 1-based target page. lopdf's `get_toc()` isn't used because it merges bookmarks with the same title, such as the "Summary" of every chapter. Real outlines are messy, so `outline_to_headings` cleans them up:

| Problem | Example | Rule |
|---|---|---|
| Bookmark with no target (a folder) | | takes the page of its first child |
| Presentation exports | `Slide 1`, `Slide 2`, … | dropped when at least half of the entries look like that |
| Single root wrapping everything | the book title | removed, repeatedly, until the top level has several entries |
| Parts above chapters | `I Basic techniques` > `Introduction` | a "Part" entry (`Part`, `Partie`, or a roman numeral + words) with children: its children are chapters, and the part keeps its own short unit |
| "Chapter N" stored next to its own sections | csbu: `Chapter 1`, `1. Everything is a file!`, `2. …` | if at least 2 top-level entries start with `Chapter`/`Chapitre`, only those, front/back matter (`Preface`, `Index`, `Appendix`, …) and parts are chapters; the rest become sections |

Sections are then the flat entries that follow a chapter (the csbu case), or otherwise the chapter's direct children. If nothing useful remains, the outline is ignored.

### 2. From the text

When there is no usable outline (course handouts, TD sheets, slide exports), `headings_from_text` scans the raw page lines, before whitespace is collapsed:

- **chapter** lines start with `Chapitre`, `Chapter` or `Chap` followed by a number or roman numeral: `CHAPITRE 2`, `Chap.2 : Oscillations libres`.
- **section** lines start with `Exercice`/`Exercise`, `Problème`/`Problem`, `Partie`/`Part`, `Section` or `Leçon`/`Lesson`, followed by a number, optionally with `N°`: `Exercice N° 3`.
- lines over 100 characters and table-of-contents pages are skipped.
- **running headers** (the same heading repeated on every slide) only count once. Synonyms share a key, so `CHAPITRE 2` and `Chap.2:` are the same chapter.
- a bare heading like `Chapitre 1` borrows the next line as its title, unless that line is a heading itself.

Exercises that only exist as images have no text, so they can't be detected.

### 3. Into units (at index time)

`build_units` turns each file's headings into **units**: contiguous page ranges that cover every page exactly once.

- **chapter units**: one per chapter heading. Pages before the first one form a "Front matter" unit.
- **section units**: one per chapter *or* section heading, titled `Chapter › Section`.
- boundaries on the same page are merged (`Exercice 1 · Exercice 2`).
- a file without headings is one unit with an empty title ("Whole document").

Use `searchit structure <part of a file name>` to print the units detected for indexed files.

**Heading detection only runs when a file is parsed.** Unchanged files keep the headings from their previous scan, so after changing the detection rules, bump `INDEX_VERSION` in `index.rs` to force a full re-parse.

## The worker pool

`workers::spawn_worker_pool(n, process)` is generic over the job type `J`, the output `O` and the error `E`:

```
            job_tx (Sender<J>)                      out_rx (Receiver<Result<O,E>>)
main ───────────────▶ [ shared queue ] ─▶ worker 1 ─┐
thread                Arc<Mutex<Receiver>>  worker 2 ─┼──▶ results ──▶ main thread
                                         … worker n ─┘
```

- Workers take jobs from one shared queue (a `Receiver` behind a `Mutex`), so a free worker always picks up the next job. Nothing is assigned ahead of time.
- When the main thread drops `job_tx`, workers finish the queue and exit.
- **Panic isolation:** each job runs inside `catch_unwind`. A panicking job becomes `Err(PoolError::Panicked)` and the worker keeps going. Without this, a single bad PDF used to kill its thread and lose its result.
- A poisoned lock is reported as `PoolError::LockPoisoned` through the same channel.

`scan.rs` uses it like this:

- **one worker per CPU core** (`config::workers()`), never more than the number of jobs,
- **largest files first**: big books start right away instead of being picked up last and parsed alone while the other cores sit idle,
- results are collected as they arrive, with a progress line per file: `[12/145] path (230 pages, 4.3s)`.

## Performance reference

Measured on a 12-core machine:

| Set | Files / pages | Full scan | Re-sync, nothing changed |
|---|---|---|---|
| Test set | 22 PDFs / 2.7k pages | 6.4s | 0.1s |
| `~/Books` | 145 PDFs / 48k pages | 40s | 1s |

Almost all of a full scan is PDF parsing. A re-sync with no changes only rebuilds the inverted index from stored text.

## Known limitations

- Scanned PDFs without a text layer produce no text (no OCR).
- Files that fail are retried on every scan.
- There is no per-file timeout, so a PDF that makes `pdftotext` hang stalls the scan.
- Chapter/section detection depends on bookmarks or recognizable heading words. Slides without bookmarks or "Chapitre" headings end up as one whole-document unit.
