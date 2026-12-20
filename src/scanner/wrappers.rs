use html2text::from_read;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::index::{ExtractedFile, FileEntry, FileStamp, Kind};
use crate::scanner::error_handling::ScanError;
use crate::structure::{self, Heading, OutlineEntry};
use crate::token::clean_extracted_text;

/// Optional external tools, detected once per scan.
#[derive(Debug, Clone, Copy)]
pub struct Tools {
    /// poppler's `pdftotext`: ~10x faster than the pure-Rust `pdf-extract`
    /// and copes with many PDFs that `pdf-extract` rejects (e.g.
    /// "InvalidTrailer"), so it is preferred when present.
    pub pdftotext: bool,
    /// `qpdf`: reads the PDF outline (bookmarks), used to find chapters and
    /// sections. Without it they are only detected from the text.
    pub qpdf: bool,
}

impl Tools {
    pub fn detect() -> Tools {
        Tools {
            pdftotext: installed("pdftotext", "-v"),
            qpdf: installed("qpdf", "--version"),
        }
    }
}

fn installed(cmd: &str, arg: &str) -> bool {
    Command::new(cmd)
        .arg(arg)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

pub fn extract(
    path: &Path,
    kind: Kind,
    stamp: FileStamp,
    tools: Tools,
) -> Result<ExtractedFile, ScanError> {
    let raw_pages: Vec<String> = match kind {
        Kind::Pdf => extract_pdf_pages(path, tools.pdftotext)?,
        Kind::Html => {
            let bytes = std::fs::read(path)?;
            // a huge width: we don't want html2text to wrap lines
            let text =
                from_read(bytes.as_slice(), 100_000).map_err(|e| ScanError::Html(e.to_string()))?;
            vec![text]
        }
        Kind::Txt => vec![String::from_utf8_lossy(&std::fs::read(path)?).into_owned()],
    };

    let headings = match kind {
        Kind::Pdf => pdf_headings(path, &raw_pages, tools.qpdf),
        // single-page files: a chapter or section is the whole file anyway
        Kind::Html | Kind::Txt => Vec::new(),
    };

    let pages = raw_pages
        .iter()
        .enumerate()
        .map(|(i, t)| (i as u32 + 1, clean_extracted_text(t)))
        .filter(|(_, t)| !t.is_empty())
        .collect();

    Ok(ExtractedFile {
        entry: FileEntry {
            path: path.to_path_buf(),
            kind,
            stamp,
            headings,
        },
        pages,
    })
}

/// Chapters/sections of a PDF: from its outline when that is meaningful,
/// otherwise from headings found in the text.
fn pdf_headings(path: &Path, raw_pages: &[String], use_qpdf: bool) -> Vec<Heading> {
    if use_qpdf {
        match qpdf_outline(path) {
            Ok(entries) => {
                let headings = structure::outline_to_headings(entries);
                if !headings.is_empty() {
                    return headings;
                }
            }
            Err(e) => eprintln!(
                "WARN: could not read the outline of {}: {e}",
                path.display()
            ),
        }
    }
    structure::headings_from_text(raw_pages)
}

/// Reads the outline with `qpdf --json`, which keeps every entry (lopdf's
/// `get_toc` merges entries with the same title, e.g. every "Summary").
fn qpdf_outline(path: &Path) -> Result<Vec<OutlineEntry>, ScanError> {
    let out = Command::new("qpdf")
        .args(["--json=2", "--json-key=outlines"])
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    // exit code 3 means "succeeded with warnings": the JSON is still valid
    let json: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| ScanError::Pdf(format!("qpdf (exit {}): {e}", out.status)))?;
    let mut entries = Vec::new();
    if let Some(items) = json.get("outlines").and_then(|o| o.as_array()) {
        walk_outline(items, 0, &mut entries);
    }
    Ok(entries)
}

fn walk_outline(items: &[serde_json::Value], depth: usize, out: &mut Vec<OutlineEntry>) {
    for item in items {
        out.push(OutlineEntry {
            depth,
            title: item
                .get("title")
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string(),
            page: item
                .get("destpageposfrom1")
                .and_then(|p| p.as_u64())
                .map(|p| p as u32),
        });
        if let Some(kids) = item.get("kids").and_then(|k| k.as_array()) {
            walk_outline(kids, depth + 1, out);
        }
    }
}

fn extract_pdf_pages(path: &Path, use_pdftotext: bool) -> Result<Vec<String>, ScanError> {
    if use_pdftotext {
        match pdftotext(path) {
            Ok(pages) => return Ok(pages),
            Err(e) => eprintln!(
                "WARN: pdftotext failed on {}: {e}, trying pdf-extract",
                path.display()
            ),
        }
    }
    // pdf-extract panics on some malformed files; turn that into an error.
    panic::catch_unwind(AssertUnwindSafe(|| {
        pdf_extract::extract_text_by_pages(path)
    }))
    .map_err(|_| ScanError::Pdf("pdf-extract panicked on this file".to_string()))?
    .map_err(|e| ScanError::Pdf(e.to_string()))
}

fn pdftotext(path: &Path) -> Result<Vec<String>, ScanError> {
    let out = Command::new("pdftotext")
        .args(["-q", "-enc", "UTF-8"])
        .arg(path)
        .arg("-")
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(ScanError::Pdf(format!(
            "pdftotext exited with {}",
            out.status
        )));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    // pages are separated by form feeds; the last one is followed by one too
    let mut pages: Vec<String> = text.split('\x0c').map(str::to_string).collect();
    if pages.last().is_some_and(|p| p.trim().is_empty()) {
        pages.pop();
    }
    Ok(pages)
}

/// Every indexable file under `path`, symlinks and hidden entries skipped.
pub fn recursive_read_directory(path: &Path, out: &mut Vec<(PathBuf, Kind)>) {
    let entries = match path.read_dir() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("WARN: cannot read directory {}: {e}", path.display());
            return;
        }
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        match entry.file_type() {
            Ok(ft) if ft.is_symlink() => {}
            Ok(ft) if ft.is_dir() => recursive_read_directory(&p, out),
            Ok(_) => {
                if let Some(kind) = Kind::from_path(&p) {
                    out.push((p, kind));
                }
            }
            Err(e) => eprintln!("WARN: cannot stat {}: {e}", p.display()),
        }
    }
}

pub fn help() {
    println!(
        "\
help for scan:
    - scan <dir> [<dir>...]   index these directories (pdf, html, txt, md)
    - scan                    re-sync the directories from the last scan

Only new or modified files are parsed again; deleted files are dropped."
    );
}
