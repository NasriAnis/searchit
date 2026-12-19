use html2text::from_read;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::index::{ExtractedFile, FileEntry, FileStamp, Kind};
use crate::scanner::error_handling::ScanError;
use crate::token::clean_extracted_text;

/// True if poppler's `pdftotext` is installed. It is ~10x faster than the
/// pure-Rust `pdf-extract` and copes with many PDFs that `pdf-extract`
/// rejects (e.g. "InvalidTrailer"), so it is preferred when present.
pub fn pdftotext_available() -> bool {
    Command::new("pdftotext")
        .arg("-v")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

pub fn extract(
    path: &Path,
    kind: Kind,
    stamp: FileStamp,
    use_pdftotext: bool,
) -> Result<ExtractedFile, ScanError> {
    let raw_pages: Vec<String> = match kind {
        Kind::Pdf => extract_pdf_pages(path, use_pdftotext)?,
        Kind::Html => {
            let bytes = std::fs::read(path)?;
            // a huge width: we don't want html2text to wrap lines
            let text =
                from_read(bytes.as_slice(), 100_000).map_err(|e| ScanError::Html(e.to_string()))?;
            vec![text]
        }
        Kind::Txt => vec![String::from_utf8_lossy(&std::fs::read(path)?).into_owned()],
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
        },
        pages,
    })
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
