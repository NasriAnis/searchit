# Index format

Code: [`src/index.rs`](../src/index.rs)

The whole index is one `Index` value, serialized with [`bincode`](https://crates.io/crates/bincode) (a compact binary encoding of the Rust structs) into `index.bin`.

## Structure

```rust
struct Index {
    version: u32,                 // INDEX_VERSION; a mismatch means "run scan again"
    roots: Vec<PathBuf>,          // folders given to the last scan
    files: Vec<FileEntry>,        // file id = position in this list
    pages: Vec<Page>,             // page id = position in this list
    terms: Vec<String>,           // vocabulary, sorted
    postings: Vec<Vec<Posting>>,  // postings[i] = where terms[i] occurs
    avg_page_len: f64,            // average Page::len, for BM25
    chapters: Units,              // chapter page ranges
    sections: Units,              // section page ranges
}

struct FileEntry { path: PathBuf, kind: Kind, stamp: FileStamp, headings: Vec<Heading> }
struct Heading   { level: Level /* Chapter | Section */, title: String, page: u32 }
struct FileStamp { size: u64, mtime_ns: u128 }        // "has this file changed?"
struct Page      { file: u32, number: u32, len: u32, text: String }
struct Posting   { page: u32, tf: u32 }

struct Units     { units: Vec<Unit>, page_to_unit: Vec<u32>, avg_len: f64 }
struct Unit      { file: u32, title: String, first_page: u32, last_page: u32, len: u32 }
```

| Field | Meaning |
|---|---|
| `Page::file` | id of the file the page belongs to |
| `Page::number` | 1-based page number, as PDF viewers show it |
| `Page::len` | number of tokens on the page |
| `Page::text` | cleaned text, used for snippets, phrases and re-indexing |
| `Posting::tf` | how many times the term appears on that page |
| `FileEntry::headings` | chapters/sections detected at scan time, see [scanning.md](scanning.md#chapters-and-sections) |
| `Unit::first_page`, `last_page` | page **ids** (positions in `pages`), inclusive. A unit is a contiguous range |
| `Unit::len` | sum of its pages' `len`, for BM25 at chapter/section level |
| `Units::page_to_unit` | for each page id, the unit containing it |

## The inverted index

An inverted index maps each word to the pages containing it, the way the index at the back of a book does:

```
terms         postings
"binary"  ->  [(page 12, tf 3), (page 98, tf 1), …]
"memory"  ->  [(page 4, tf 2), (page 12, tf 7), …]
```

To answer a query, searchit only reads the posting lists of the query's words instead of scanning every page. The old design looped over every page for every query word.

- `terms` is **sorted**, so `term_id(word)` is a binary search and `terms_with_prefix("oscill")` is a binary search plus a short scan. That makes prefix matching cheap.
- Each posting list is **sorted by page id**.
- The **document frequency** of a term (the number of pages containing it, used by idf) is just `postings[i].len()`, so it isn't stored separately.

## Building

`Index::build(roots, extracted_files, threads)`:

1. Sort files by path, so file ids are stable and output is deterministic.
2. Flatten all pages into `pages`.
3. Split the pages into one chunk per thread (`std::thread::scope`). Each thread tokenizes its pages and builds a partial `term -> postings` map plus page lengths.
4. Merge the partial maps **in chunk order**, so postings stay sorted by page.
5. Sort the vocabulary and split it into the parallel `terms` / `postings` vectors.
6. Compute `avg_page_len`.
7. Build the chapter and section `Units` from each file's headings (`structure::build_units`).

Units don't need their own inverted index. At query time, a unit's term frequency is the sum of its pages' postings, found through `page_to_unit`.

`Index::into_extracted()` does the reverse: it regroups stored pages by file. `scan` uses it so unchanged files are reused without re-parsing.

## Saving and loading

- `save` writes `index.tmp` and renames it to `index.bin`. A rename is atomic on the same filesystem, so a crash mid-write or a server reading at the same moment never sees a partial file.
- `load` fails with a clear message if the file is missing ("run `searchit scan <dir>` first") or if `version` doesn't match.

**When you change any of these structs, or how text and headings are extracted, bump `INDEX_VERSION`.** Otherwise old index files would deserialize into garbage or fail with a cryptic error, and cached files would keep data extracted by the old code. The current version is 3.

## Size

The page text dominates. For reference, 48k pages from 145 PDFs (1 GB) give a ~160 MB index, which loads in about 110ms.
