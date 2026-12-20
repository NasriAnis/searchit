//! Document structure: chapters and sections.
//!
//! Search can rank whole chapters or sections instead of single pages. For
//! that, every file gets a list of [`Heading`]s at scan time, from:
//!
//! 1. the PDF outline (bookmarks), cleaned up by [`outline_to_headings`]:
//!    outlines are messy (a single "book title" root, "Part I/II" levels,
//!    "Chapter 1" stored next to its own sections, "Slide 1, Slide 2…" in
//!    presentation exports), so a few heuristics pick the chapter level;
//! 2. otherwise the text itself, by [`headings_from_text`]: lines such as
//!    "Chapitre 2", "Chap.2 : …", "Exercice 3", "Partie II".
//!
//! At index time [`build_units`] turns headings into *units*: contiguous page
//! ranges that cover every page of a file exactly once, so a chapter can be
//! scored as one document.

use serde::{Deserialize, Serialize};

use crate::index::{FileEntry, Page};
use crate::token;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Chapter,
    Section,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Heading {
    pub level: Level,
    pub title: String,
    /// 1-based page where it starts.
    pub page: u32,
}

/// One raw outline (bookmark) entry, in document order.
#[derive(Debug, Clone)]
pub struct OutlineEntry {
    /// 0 for top-level entries.
    pub depth: usize,
    pub title: String,
    /// 1-based target page, if the bookmark points to one.
    pub page: Option<u32>,
}

/// A chapter or section: a contiguous range of pages of one file.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Unit {
    pub file: u32,
    /// Empty when the unit is a whole document without detected structure.
    pub title: String,
    /// First and last page ids (indexes into `Index::pages`), inclusive.
    pub first_page: u32,
    pub last_page: u32,
    /// Total number of tokens, for BM25 length normalisation.
    pub len: u32,
}

#[derive(Serialize, Deserialize, Debug, Default)]
pub struct Units {
    pub units: Vec<Unit>,
    /// page id -> unit id
    pub page_to_unit: Vec<u32>,
    pub avg_len: f64,
}

pub const FRONT_MATTER: &str = "Front matter";
const MAX_TITLE_CHARS: usize = 90;

// --- title classification -------------------------------------------------

fn words(title: &str) -> Vec<String> {
    token::tokenize(title)
}

fn is_number(w: &str) -> bool {
    !w.is_empty() && w.len() <= 3 && w.chars().all(|c| c.is_ascii_digit())
}

fn is_roman(w: &str) -> bool {
    !w.is_empty() && w.len() <= 5 && w.chars().all(|c| matches!(c, 'i' | 'v' | 'x'))
}

fn is_slide_title(title: &str) -> bool {
    let w = words(title);
    !w.is_empty() && w.len() <= 2 && (w[0] == "slide" || w[0] == "diapositive")
}

fn is_chapter_title(title: &str) -> bool {
    words(title)
        .first()
        .is_some_and(|w| matches!(w.as_str(), "chapter" | "chapitre" | "chap"))
}

/// "Part II", "Partie 1", or a bare roman numeral like "I Basic techniques".
fn is_part_title(title: &str) -> bool {
    let w = words(title);
    match w.first() {
        Some(first) if matches!(first.as_str(), "part" | "partie" | "livre" | "book") => true,
        Some(first) => is_roman(first) && w.len() > 1,
        None => false,
    }
}

/// Front/back matter that deserves its own chapter-level unit.
fn is_matter_title(title: &str) -> bool {
    words(title).first().is_some_and(|w| {
        matches!(
            w.as_str(),
            "preface"
                | "introduction"
                | "foreword"
                | "avant"
                | "appendix"
                | "appendices"
                | "annexe"
                | "annexes"
                | "glossary"
                | "glossaire"
                | "index"
                | "bibliography"
                | "bibliographie"
                | "references"
                | "conclusion"
                | "acknowledgments"
                | "acknowledgements"
                | "remerciements"
                | "contents"
                | "sommaire"
                | "epilogue"
                | "afterword"
                | "prologue"
        )
    })
}

/// Chapters that only point elsewhere: a table of contents, a back-of-book
/// index, a bibliography. They contain every keyword of the book without
/// explaining anything, so search ranks them down.
pub fn is_pointer_title(title: &str) -> bool {
    let w = words(title);
    match w.first().map(String::as_str) {
        Some(
            "index" | "contents" | "sommaire" | "bibliography" | "bibliographie" | "references",
        ) => w.len() <= 3,
        Some("table") => w.get(1).is_some_and(|x| x == "of" || x == "des"),
        _ => false,
    }
}

fn clip(title: &str) -> String {
    // outline titles can contain NULs and other control characters
    let t = title
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if t.chars().count() <= MAX_TITLE_CHARS {
        t
    } else {
        let mut s: String = t.chars().take(MAX_TITLE_CHARS - 1).collect();
        s.push('…');
        s
    }
}

// --- outline --------------------------------------------------------------

/// Index of the entry after the subtree rooted at `i`.
fn subtree_end(e: &[OutlineEntry], i: usize) -> usize {
    let d = e[i].depth;
    let mut j = i + 1;
    while j < e.len() && e[j].depth > d {
        j += 1;
    }
    j
}

fn children(e: &[OutlineEntry], i: usize) -> Vec<usize> {
    let d = e[i].depth;
    (i + 1..subtree_end(e, i))
        .filter(|&j| e[j].depth == d + 1)
        .collect()
}

/// Picks chapters and sections out of a raw outline. Returns an empty list
/// when the outline carries no useful structure.
pub fn outline_to_headings(entries: Vec<OutlineEntry>) -> Vec<Heading> {
    let mut e = entries;

    // Bookmarks without a target page (pure folders) take the page of their
    // first descendant that has one.
    for i in 0..e.len() {
        if e[i].page.is_none() {
            let end = subtree_end(&e, i);
            e[i].page = e[i + 1..end].iter().find_map(|x| x.page);
        }
    }
    e.retain(|x| x.page.is_some() && !x.title.trim().is_empty());

    // Presentation exports: "Slide 1", "Slide 2", … carry nothing.
    let slides = e.iter().filter(|x| is_slide_title(&x.title)).count();
    if slides * 2 >= e.len() {
        e.retain(|x| !is_slide_title(&x.title));
    }

    // A single top-level entry (usually the book title) wrapping everything.
    while let Some(min) = e.iter().map(|x| x.depth).min() {
        let top: Vec<usize> = (0..e.len()).filter(|&i| e[i].depth == min).collect();
        if top.len() == 1 && e.len() > 1 {
            e.remove(top[0]);
        } else {
            break;
        }
    }
    if e.len() <= 1 {
        return Vec::new();
    }

    // Chapter candidates: top-level entries, except "Part" entries with
    // children, whose children are the chapters (the part itself is kept so
    // its intro pages get a unit of their own).
    let min = e.iter().map(|x| x.depth).min().unwrap_or(0);
    let mut candidates: Vec<usize> = Vec::new();
    for i in (0..e.len()).filter(|&i| e[i].depth == min) {
        candidates.push(i);
        let kids = children(&e, i);
        if is_part_title(&e[i].title) && !kids.is_empty() {
            candidates.extend(kids);
        }
    }

    // When some entries are explicitly "Chapter N", the others at that level
    // are really sections stored flat next to them.
    let explicit = candidates
        .iter()
        .filter(|&&i| is_chapter_title(&e[i].title))
        .count();
    let (chapters, demoted): (Vec<usize>, Vec<usize>) = if explicit >= 2 {
        candidates.iter().partition(|&&i| {
            let t = &e[i].title;
            is_chapter_title(t) || is_matter_title(t) || is_part_title(t)
        })
    } else {
        (candidates.clone(), Vec::new())
    };

    let mut sections: Vec<usize> = demoted.clone();
    for (k, &c) in chapters.iter().enumerate() {
        let next = chapters.get(k + 1).copied().unwrap_or(e.len());
        let has_flat_sections = demoted.iter().any(|&d| d > c && d < next);
        if !has_flat_sections {
            sections.extend(
                children(&e, c)
                    .into_iter()
                    .filter(|j| !candidates.contains(j)),
            );
        }
    }

    let mut out: Vec<(usize, Heading)> = Vec::new();
    for (list, level) in [(&chapters, Level::Chapter), (&sections, Level::Section)] {
        for &i in list {
            out.push((
                i,
                Heading {
                    level,
                    title: clip(&e[i].title),
                    page: e[i].page.unwrap_or(1),
                },
            ));
        }
    }
    // document order: by page, then outline order
    out.sort_by_key(|(i, h)| (h.page, *i));
    out.into_iter().map(|(_, h)| h).collect()
}

// --- text heuristics ------------------------------------------------------

/// A line that looks like "Chapitre 2", "Chap.2 : …", "Exercice N° 3":
/// returns its level, a key identifying it ("chapter 2"), and whether the
/// line is only the keyword and number (no title of its own).
fn parse_heading_line(line: &str) -> Option<(Level, String, bool)> {
    if line.is_empty() || line.chars().count() > 100 {
        return None;
    }
    let w = words(line);
    if w.len() < 2 {
        return None;
    }
    // synonyms share a key, so "CHAPITRE 2" and a "Chap.2:" running
    // header are recognised as the same chapter
    let (level, kind) = match w[0].as_str() {
        "chapitre" | "chapter" | "chap" => (Level::Chapter, "chapter"),
        "exercice" | "exercise" => (Level::Section, "exercise"),
        "probleme" | "problem" => (Level::Section, "problem"),
        "partie" | "part" => (Level::Section, "part"),
        "section" => (Level::Section, "section"),
        "lecon" | "lesson" => (Level::Section, "lesson"),
        _ => return None,
    };
    // "Exercice 3", "Exercice N° 3", "Chapitre II"
    let ni = if matches!(w[1].as_str(), "n" | "no" | "num" | "numero") {
        2
    } else {
        1
    };
    let num = w.get(ni)?;
    if !(is_number(num) || is_roman(num)) {
        return None;
    }
    let key = format!("{kind} {}", num.trim_start_matches('0'));
    Some((level, key, w.len() <= ni + 1))
}

/// Finds headings in raw (uncleaned, line-structured) page text. Used when a
/// PDF has no usable outline: course handouts, exercise sheets, slides.
pub fn headings_from_text(raw_pages: &[String]) -> Vec<Heading> {
    let mut out: Vec<Heading> = Vec::new();
    // last chapter / section seen, to skip running headers
    let mut last_chapter: Option<String> = None;
    let mut last_section: Option<String> = None;

    for (pi, page) in raw_pages.iter().enumerate() {
        if page.matches(". . .").count() >= 3 {
            continue; // table of contents
        }
        let lines: Vec<&str> = page.lines().map(str::trim).collect();
        for (li, line) in lines.iter().enumerate() {
            let Some((level, key, bare)) = parse_heading_line(line) else {
                continue;
            };
            // Running headers repeat the same heading on every page/slide.
            let last = match level {
                Level::Chapter => &mut last_chapter,
                Level::Section => &mut last_section,
            };
            if last.as_ref() == Some(&key) {
                continue;
            }
            *last = Some(key);
            if level == Level::Chapter {
                last_section = None; // "Exercice 1" may come again in the next chapter
            }

            let mut title = line.to_string();
            if bare {
                // just "Chapitre 1": borrow the next line as a title, unless
                // it is a heading itself
                if let Some(next) = lines[li + 1..].iter().find(|l| !l.is_empty())
                    && parse_heading_line(next).is_none()
                {
                    title = format!("{title} – {next}");
                }
            }
            out.push(Heading {
                level,
                title: clip(&title),
                page: pi as u32 + 1,
            });
        }
    }
    out
}

// --- units ------------------------------------------------------------------

/// Builds the chapter (`Level::Chapter`) or section (`Level::Section`) units
/// for the whole index. `pages` must be grouped by file and sorted by number,
/// which `Index::build` guarantees.
pub fn build_units(files: &[FileEntry], pages: &[Page], level: Level) -> Units {
    let mut units: Vec<Unit> = Vec::new();
    let mut page_to_unit: Vec<u32> = vec![0; pages.len()];

    let mut start = 0;
    while start < pages.len() {
        let file = pages[start].file;
        let mut end = start;
        while end < pages.len() && pages[end].file == file {
            end += 1;
        }
        let bounds = boundaries(&files[file as usize].headings, level);

        // pages[start..end] belong to `file`; assign each to a boundary
        let mut current: Option<usize> = None; // boundary index, None = front matter
        let mut open: Option<Unit> = None;
        for pid in start..end {
            let number = pages[pid].number;
            let mut b = current;
            while bounds
                .get(b.map_or(0, |x| x + 1))
                .is_some_and(|(p, _)| *p <= number)
            {
                b = Some(b.map_or(0, |x| x + 1));
            }
            if open.is_none() || b != current {
                if let Some(u) = open.take() {
                    units.push(u);
                }
                let title = match b {
                    Some(i) => bounds[i].1.clone(),
                    None if bounds.is_empty() => String::new(),
                    None => FRONT_MATTER.to_string(),
                };
                open = Some(Unit {
                    file,
                    title,
                    first_page: pid as u32,
                    last_page: pid as u32,
                    len: 0,
                });
                current = b;
            }
            let u = open.as_mut().expect("unit opened above");
            u.last_page = pid as u32;
            u.len += pages[pid].len;
            page_to_unit[pid] = units.len() as u32;
        }
        if let Some(u) = open.take() {
            units.push(u);
        }
        start = end;
    }

    let total: u64 = units.iter().map(|u| u.len as u64).sum();
    let avg_len = if units.is_empty() {
        0.0
    } else {
        total as f64 / units.len() as f64
    };
    Units {
        units,
        page_to_unit,
        avg_len,
    }
}

/// (start page, title) for each unit boundary of a file, sorted by page,
/// with boundaries on the same page merged.
fn boundaries(headings: &[Heading], level: Level) -> Vec<(u32, String)> {
    let mut out: Vec<(u32, String)> = Vec::new();
    let mut chapter: Option<&str> = None;
    for h in headings {
        let title = match (level, h.level) {
            (Level::Chapter, Level::Section) => continue,
            (_, Level::Chapter) => {
                chapter = Some(&h.title);
                h.title.clone()
            }
            (Level::Section, Level::Section) => match chapter {
                Some(c) => format!("{c} › {}", h.title),
                None => h.title.clone(),
            },
        };
        let page = h.page.max(1);
        match out.last_mut() {
            Some((p, t)) if *p == page => {
                if title.starts_with(t.as_str()) {
                    *t = title; // "Ch. 3" then "Ch. 3 › 3.1": keep the precise one
                } else if !t.ends_with('…') {
                    if t.matches(" · ").count() >= 2 {
                        t.push_str(" · …");
                    } else {
                        *t = format!("{t} · {title}");
                    }
                }
            }
            _ => out.push((page, title)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{FileStamp, Kind};
    use std::path::PathBuf;

    fn o(depth: usize, title: &str, page: u32) -> OutlineEntry {
        OutlineEntry {
            depth,
            title: title.to_string(),
            page: Some(page),
        }
    }

    fn summary(h: &[Heading]) -> Vec<String> {
        h.iter()
            .map(|h| {
                let l = if h.level == Level::Chapter { "C" } else { "S" };
                format!("{l}:{}@{}", h.title, h.page)
            })
            .collect()
    }

    #[test]
    fn pointer_titles() {
        for t in [
            "Index",
            "Contents",
            "Table of Contents",
            "Table des matières",
            "Bibliography",
        ] {
            assert!(is_pointer_title(t), "{t}");
        }
        for t in [
            "Index Structures and B-Trees",
            "2. Indexes",
            "Tables",
            "Introduction",
        ] {
            assert!(!is_pointer_title(t), "{t}");
        }
    }

    #[test]
    fn titles_lose_control_characters() {
        assert_eq!(
            clip("Chapter 3 The Kernel\0\0\0\u{1b}[31m"),
            "Chapter 3 The Kernel [31m"
        );
    }

    #[test]
    fn plain_book_outline() {
        let h = outline_to_headings(vec![
            o(0, "Preface", 7),
            o(0, "1 Introduction", 11),
            o(1, "1.1 Number Systems", 11),
            o(2, "1.1.1 Decimal", 11),
            o(1, "1.2 Organization", 14),
            o(0, "2 Basics", 30),
        ]);
        assert_eq!(
            summary(&h),
            vec![
                "C:Preface@7",
                "C:1 Introduction@11",
                "S:1.1 Number Systems@11",
                "S:1.2 Organization@14",
                "C:2 Basics@30"
            ]
        );
    }

    #[test]
    fn single_root_and_flat_chapter_entries() {
        // csbu: book title as root, "Chapter N" next to its own sections
        let h = outline_to_headings(vec![
            o(0, "Computer Science from the Bottom Up", 1),
            o(1, "Introduction", 13),
            o(1, "Chapter 1. Unix and C", 15),
            o(1, "1. Everything is a file!", 15),
            o(1, "2. Implementing abstraction", 16),
            o(2, "2.1. With C", 17),
            o(1, "Chapter 2. Binary", 40),
            o(1, "1. Binary Theory", 40),
        ]);
        assert_eq!(
            summary(&h),
            vec![
                "C:Introduction@13",
                "C:Chapter 1. Unix and C@15",
                "S:1. Everything is a file!@15",
                "S:2. Implementing abstraction@16",
                "C:Chapter 2. Binary@40",
                "S:1. Binary Theory@40"
            ]
        );
    }

    #[test]
    fn parts_are_split_into_chapters() {
        let h = outline_to_headings(vec![
            o(0, "Preface", 9),
            o(0, "I Basic techniques", 11),
            o(1, "Introduction", 13),
            o(2, "Input and output", 14),
            o(1, "Sorting", 29),
            o(0, "II Graph algorithms", 100),
            o(1, "Basics of graphs", 101),
        ]);
        let chapters: Vec<_> = h
            .iter()
            .filter(|h| h.level == Level::Chapter)
            .map(|h| h.title.as_str())
            .collect();
        assert_eq!(
            chapters,
            vec![
                "Preface",
                "I Basic techniques",
                "Introduction",
                "Sorting",
                "II Graph algorithms",
                "Basics of graphs"
            ]
        );
        assert!(summary(&h).contains(&"S:Input and output@14".to_string()));
    }

    #[test]
    fn slide_outlines_are_ignored() {
        let mut e = vec![o(0, "Chap 2", 1)];
        e.extend((1..=20).map(|i| o(1, &format!("Slide {i}"), i)));
        assert!(outline_to_headings(e).is_empty());
    }

    #[test]
    fn bare_heading_does_not_borrow_another_heading() {
        let pages = vec!["Exercice 5\n\nExercice 6\n\nDR. X".to_string()];
        assert_eq!(
            summary(&headings_from_text(&pages)),
            vec!["S:Exercice 5@1", "S:Exercice 6 – DR. X@1"]
        );
    }

    #[test]
    fn headings_from_course_text() {
        let pages = vec![
            "Université X\nCHAPITRE 1\nGénéralités sur les oscillations\n".to_string(),
            "Exercice 1 :\nUne particule vibre\nExercice N° 2\nsuite".to_string(),
            "CHAPITRE 2 : OSCILLATIONS LIBRES\nChap.2: OSCILLATIONS LIBRES\ntexte".to_string(),
            "Chap.2: OSCILLATIONS LIBRES\nExercice 1\nencore".to_string(),
            "Chap.2: OSCILLATIONS LIBRES\nencore".to_string(),
            "voir le chapitre 1 pour les détails, c'est une phrase\nexercice facile".to_string(),
        ];
        assert_eq!(
            summary(&headings_from_text(&pages)),
            vec![
                "C:CHAPITRE 1 – Généralités sur les oscillations@1",
                "S:Exercice 1 : – Une particule vibre@2",
                "S:Exercice N° 2 – suite@2",
                "C:CHAPITRE 2 : OSCILLATIONS LIBRES@3",
                "S:Exercice 1 – encore@4"
            ]
        );
    }

    fn file(headings: Vec<Heading>) -> FileEntry {
        FileEntry {
            path: PathBuf::from("f.pdf"),
            kind: Kind::Pdf,
            stamp: FileStamp {
                size: 0,
                mtime_ns: 0,
            },
            headings,
        }
    }

    fn pages(numbers: &[u32]) -> Vec<Page> {
        numbers
            .iter()
            .map(|&n| Page {
                file: 0,
                number: n,
                len: 10,
                text: String::new(),
            })
            .collect()
    }

    fn h(level: Level, title: &str, page: u32) -> Heading {
        Heading {
            level,
            title: title.into(),
            page,
        }
    }

    #[test]
    fn units_cover_every_page_once() {
        let f = file(vec![
            h(Level::Chapter, "Ch1", 3),
            h(Level::Section, "1.1", 3),
            h(Level::Section, "1.2", 5),
            h(Level::Chapter, "Ch2", 7),
        ]);
        let ps = pages(&[1, 2, 3, 4, 5, 6, 8, 9]); // page 7 is empty
        let ch = build_units(&[f.clone()], &ps, Level::Chapter);
        let titles: Vec<_> = ch
            .units
            .iter()
            .map(|u| (u.title.as_str(), u.first_page, u.last_page))
            .collect();
        assert_eq!(
            titles,
            vec![(FRONT_MATTER, 0, 1), ("Ch1", 2, 5), ("Ch2", 6, 7)]
        );
        assert_eq!(ch.page_to_unit, vec![0, 0, 1, 1, 1, 1, 2, 2]);
        assert_eq!(ch.units[1].len, 40);

        let sec = build_units(&[f], &ps, Level::Section);
        let titles: Vec<_> = sec.units.iter().map(|u| u.title.as_str()).collect();
        assert_eq!(titles, vec![FRONT_MATTER, "Ch1 › 1.1", "Ch1 › 1.2", "Ch2"]);
    }

    #[test]
    fn no_headings_means_whole_document() {
        let u = build_units(&[file(vec![])], &pages(&[1, 2, 3]), Level::Section);
        assert_eq!(u.units.len(), 1);
        assert_eq!(u.units[0].title, "");
        assert_eq!((u.units[0].first_page, u.units[0].last_page), (0, 2));
    }

    #[test]
    fn same_page_sections_are_merged() {
        let f = file(vec![
            h(Level::Section, "Exercice 1", 1),
            h(Level::Section, "Exercice 2", 1),
            h(Level::Section, "Exercice 3", 2),
        ]);
        let u = build_units(&[f], &pages(&[1, 2]), Level::Section);
        let titles: Vec<_> = u.units.iter().map(|u| u.title.as_str()).collect();
        assert_eq!(titles, vec!["Exercice 1 · Exercice 2", "Exercice 3"]);
    }
}
