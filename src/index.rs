//! On-disk inverted index.
//!
//! One file (bincode) holds everything:
//! - the list of indexed files with their mtime/size (used to skip unchanged
//!   files on the next scan),
//! - the text of every page (used for snippets and for re-indexing without
//!   re-parsing the PDF),
//! - an inverted index: term -> list of (page, term frequency),
//! - chapter and section units (page ranges, see `structure.rs`), so search
//!   can rank whole chapters/sections instead of single pages.
//!
//! Scores are computed at query time (BM25), so nothing in here depends on the
//! size of the collection and adding a file never requires recomputing
//! "tf-idf" values for all the others.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, BufWriter};
use std::path::{Path, PathBuf};
use std::thread;

use crate::structure::{self, Heading, Level, Units};
use crate::token;

const INDEX_VERSION: u32 = 3;

/// What one indexing thread produces: page lengths and term -> postings.
type PartialIndex = (Vec<u32>, HashMap<String, Vec<Posting>>);

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Pdf,
    Html,
    Txt,
}

impl Kind {
    pub fn from_path(path: &Path) -> Option<Kind> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "pdf" => Some(Kind::Pdf),
            "html" | "htm" => Some(Kind::Html),
            "txt" | "md" => Some(Kind::Txt),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Kind::Pdf => "pdf",
            Kind::Html => "html",
            Kind::Txt => "txt",
        }
    }
}

/// Identity of a file on disk. If any of this changes, the file is re-parsed.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct FileStamp {
    pub size: u64,
    pub mtime_ns: u128,
}

impl FileStamp {
    pub fn of(path: &Path) -> io::Result<FileStamp> {
        let meta = std::fs::metadata(path)?;
        let mtime_ns = meta
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        Ok(FileStamp {
            size: meta.len(),
            mtime_ns,
        })
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct FileEntry {
    pub path: PathBuf,
    pub kind: Kind,
    pub stamp: FileStamp,
    /// Chapters and sections found at scan time (outline or text).
    pub headings: Vec<Heading>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Page {
    pub file: u32,
    /// 1-based page number, as shown by PDF viewers.
    pub number: u32,
    /// Number of tokens on the page (BM25 length normalisation).
    pub len: u32,
    pub text: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy)]
pub struct Posting {
    pub page: u32,
    pub tf: u32,
}

/// The output of parsing one file: its text, page by page.
#[derive(Debug, Clone)]
pub struct ExtractedFile {
    pub entry: FileEntry,
    /// (1-based page number, cleaned text). Empty pages are left out.
    pub pages: Vec<(u32, String)>,
}

#[derive(Serialize, Deserialize, Debug, Default)]
pub struct Index {
    pub version: u32,
    /// Directories given to the last `scan`, re-used by a bare `scan`.
    pub roots: Vec<PathBuf>,
    pub files: Vec<FileEntry>,
    pub pages: Vec<Page>,
    /// Sorted, so prefix lookups are a binary search.
    pub terms: Vec<String>,
    /// postings[i] belongs to terms[i], sorted by page.
    pub postings: Vec<Vec<Posting>>,
    pub avg_page_len: f64,
    pub chapters: Units,
    pub sections: Units,
}

impl Index {
    pub fn load(path: &Path) -> io::Result<Index> {
        let file = File::open(path).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                io::Error::new(
                    e.kind(),
                    format!(
                        "no index found at {}, run `searchit scan <dir>` first",
                        path.display()
                    ),
                )
            } else {
                e
            }
        })?;
        let index: Index = bincode::deserialize_from(BufReader::new(file))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if index.version != INDEX_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "index was built by another version of searchit, run `searchit scan` again",
            ));
        }
        Ok(index)
    }

    /// Writes to a temporary file and renames it, so a crash mid-write (or a
    /// server reading at the same time) never sees a half-written index.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        {
            let mut w = BufWriter::new(File::create(&tmp)?);
            bincode::serialize_into(&mut w, self).map_err(io::Error::other)?;
            io::Write::flush(&mut w)?;
        }
        std::fs::rename(tmp, path)
    }

    /// Turns the stored pages back into per-file extraction results, so a new
    /// scan can reuse them for files that did not change.
    pub fn into_extracted(self) -> HashMap<PathBuf, ExtractedFile> {
        let mut out: HashMap<PathBuf, ExtractedFile> = HashMap::new();
        let mut by_id: Vec<Vec<(u32, String)>> = vec![Vec::new(); self.files.len()];
        for p in self.pages {
            by_id[p.file as usize].push((p.number, p.text));
        }
        for (entry, pages) in self.files.into_iter().zip(by_id) {
            out.insert(entry.path.clone(), ExtractedFile { entry, pages });
        }
        out
    }

    pub fn build(roots: Vec<PathBuf>, mut extracted: Vec<ExtractedFile>, threads: usize) -> Index {
        extracted.sort_by(|a, b| a.entry.path.cmp(&b.entry.path));

        let mut files = Vec::with_capacity(extracted.len());
        let mut pages = Vec::new();
        for (file_id, ex) in extracted.into_iter().enumerate() {
            for (number, text) in ex.pages {
                pages.push(Page {
                    file: file_id as u32,
                    number,
                    len: 0,
                    text,
                });
            }
            files.push(ex.entry);
        }

        // Tokenizing is the expensive part of building: split the pages
        // between threads, each building a partial term -> postings map.
        let threads = threads.max(1);
        let chunk = pages.len().div_ceil(threads).max(1);
        let partials: Vec<PartialIndex> = thread::scope(|s| {
            let handles: Vec<_> = pages
                .chunks(chunk)
                .enumerate()
                .map(|(ci, slice)| {
                    s.spawn(move || {
                        let base = ci * chunk;
                        let mut lens = Vec::with_capacity(slice.len());
                        let mut map: HashMap<String, Vec<Posting>> = HashMap::new();
                        for (i, page) in slice.iter().enumerate() {
                            let counts = token::count_individual_token(token::tokenize(&page.text));
                            lens.push(counts.values().sum());
                            let page_id = (base + i) as u32;
                            for (term, tf) in counts {
                                map.entry(term)
                                    .or_default()
                                    .push(Posting { page: page_id, tf });
                            }
                        }
                        (lens, map)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("indexing thread panicked"))
                .collect()
        });

        // Chunks are merged in order, so postings stay sorted by page.
        let mut merged: HashMap<String, Vec<Posting>> = HashMap::new();
        let mut page_i = 0;
        for (lens, map) in partials {
            for len in lens {
                pages[page_i].len = len;
                page_i += 1;
            }
            for (term, mut list) in map {
                merged.entry(term).or_default().append(&mut list);
            }
        }
        for list in merged.values_mut() {
            list.sort_unstable_by_key(|p| p.page);
        }

        let mut entries: Vec<(String, Vec<Posting>)> = merged.into_iter().collect();
        entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let (terms, postings): (Vec<String>, Vec<Vec<Posting>>) = entries.into_iter().unzip();

        let total: u64 = pages.iter().map(|p| p.len as u64).sum();
        let avg_page_len = if pages.is_empty() {
            0.0
        } else {
            total as f64 / pages.len() as f64
        };

        let chapters = structure::build_units(&files, &pages, Level::Chapter);
        let sections = structure::build_units(&files, &pages, Level::Section);

        Index {
            version: INDEX_VERSION,
            roots,
            files,
            pages,
            terms,
            postings,
            avg_page_len,
            chapters,
            sections,
        }
    }

    pub fn term_id(&self, term: &str) -> Option<usize> {
        self.terms.binary_search_by(|t| t.as_str().cmp(term)).ok()
    }

    /// Ids of all terms starting with `prefix`.
    pub fn terms_with_prefix(&self, prefix: &str) -> std::ops::Range<usize> {
        let start = self.terms.partition_point(|t| t.as_str() < prefix);
        let len = self.terms[start..]
            .iter()
            .take_while(|t| t.starts_with(prefix))
            .count();
        start..start + len
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(path: &str, pages: &[&str]) -> ExtractedFile {
        ExtractedFile {
            entry: FileEntry {
                path: PathBuf::from(path),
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
        }
    }

    #[test]
    fn build_and_lookup() {
        let idx = Index::build(
            vec![],
            vec![
                fake("b", &["apple banana", "apple apple"]),
                fake("a", &["cherry"]),
            ],
            3,
        );
        // files are sorted by path, so "a" is file 0
        assert_eq!(idx.files[0].path, PathBuf::from("a"));
        let apple = &idx.postings[idx.term_id("apple").unwrap()];
        assert_eq!(apple.len(), 2);
        assert!(apple.windows(2).all(|w| w[0].page < w[1].page));
        assert_eq!(apple[1].tf, 2);
        assert_eq!(idx.pages[0].len, 1);
        assert_eq!(idx.terms_with_prefix("ap").len(), 1);
        assert_eq!(idx.terms_with_prefix("zz").len(), 0);
    }

    #[test]
    fn roundtrip_through_extracted() {
        let idx = Index::build(vec![], vec![fake("x", &["one", "two"])], 1);
        let ex = idx.into_extracted();
        assert_eq!(ex[&PathBuf::from("x")].pages.len(), 2);
    }
}
