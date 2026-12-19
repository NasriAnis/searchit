use html2text::from_read;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};

use crate::index::{ExtractedFile, FileEntry, FileStamp, Kind};
use crate::scanner::error_handling::ScanError;
use crate::token::clean_extracted_text;

pub fn extract(path: &Path, kind: Kind, stamp: FileStamp) -> Result<ExtractedFile, ScanError> {
    let raw_pages: Vec<String> = match kind {
        Kind::Pdf => extract_pdf_pages(path)?,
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

fn extract_pdf_pages(path: &Path) -> Result<Vec<String>, ScanError> {
    // pdf-extract panics on some malformed files; turn that into an error.
    panic::catch_unwind(AssertUnwindSafe(|| {
        pdf_extract::extract_text_by_pages(path)
    }))
    .map_err(|_| ScanError::Pdf("pdf-extract panicked on this file".to_string()))?
    .map_err(|e| ScanError::Pdf(e.to_string()))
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
