use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use crate::config;
use crate::index::{ExtractedFile, FileStamp, Index, Kind};
use crate::scanner::error_handling::ScanError;
use crate::scanner::wrappers;
use crate::workers::spawn_worker_pool;

struct ScanJob {
    path: PathBuf,
    kind: Kind,
    stamp: FileStamp,
}

pub fn run(args: Vec<String>) -> Result<(), ScanError> {
    if args.iter().skip(2).any(|a| a == "--help" || a == "-h") {
        wrappers::help();
        return Ok(());
    }
    let started = Instant::now();
    let index_path = config::index_path();

    // The previous index is the cache: unchanged files are not parsed again.
    let previous = match Index::load(&index_path) {
        Ok(idx) => Some(idx),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            eprintln!("WARN: ignoring existing index ({e}), rebuilding from scratch");
            None
        }
    };

    let roots: Vec<PathBuf> = if args.len() > 2 {
        args[2..]
            .iter()
            .map(|a| {
                std::fs::canonicalize(a)
                    .map_err(|e| ScanError::InFile(a.into(), Box::new(e.into())))
            })
            .collect::<Result<_, _>>()?
    } else {
        match &previous {
            Some(idx) if !idx.roots.is_empty() => idx.roots.clone(),
            _ => {
                wrappers::help();
                return Err(ScanError::CommandError(
                    "no directory given and nothing scanned before".into(),
                ));
            }
        }
    };
    let mut cache: HashMap<PathBuf, ExtractedFile> =
        previous.map(Index::into_extracted).unwrap_or_default();

    for r in &roots {
        println!("INFO: scanning {}", r.display());
    }
    let mut found: Vec<(PathBuf, Kind)> = Vec::new();
    for r in &roots {
        if r.is_file() {
            if let Some(kind) = Kind::from_path(r) {
                found.push((r.clone(), kind));
            }
        } else {
            wrappers::recursive_read_directory(r, &mut found);
        }
    }
    found.sort();
    found.dedup();

    let mut kept: Vec<ExtractedFile> = Vec::new();
    let mut jobs: Vec<ScanJob> = Vec::new();
    for (path, kind) in found {
        let stamp = match FileStamp::of(&path) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("WARN: cannot stat {}: {e}", path.display());
                continue;
            }
        };
        match cache.remove(&path) {
            Some(old) if old.entry.stamp == stamp && old.entry.kind == kind => kept.push(old),
            _ => jobs.push(ScanJob { path, kind, stamp }),
        }
    }
    let removed = cache.len();
    drop(cache);

    // Biggest files first: the long jobs start early instead of one huge
    // book being parsed alone at the very end while other cores sit idle.
    jobs.sort_by_key(|j| std::cmp::Reverse(j.stamp.size));

    let tools = wrappers::Tools::detect();
    if jobs.iter().any(|j| j.kind == Kind::Pdf) {
        if !tools.pdftotext {
            println!(
                "INFO: `pdftotext` (poppler) not found, using pdf-extract. Installing poppler makes scanning much faster."
            );
        }
        if !tools.qpdf {
            println!(
                "INFO: `qpdf` not found, chapters/sections will only be detected from the text. Install qpdf to use PDF bookmarks."
            );
        }
    }
    let n_workers = config::workers().min(jobs.len()).max(1);
    println!(
        "INFO: {} file(s) unchanged, {} to parse with {} worker(s), {} removed",
        kept.len(),
        jobs.len(),
        n_workers,
        removed
    );

    let total_jobs = jobs.len();
    let parse_started = Instant::now();
    let (job_tx, results_rx, handles) = spawn_worker_pool(n_workers, move |job: ScanJob| {
        let t = Instant::now();
        wrappers::extract(&job.path, job.kind, job.stamp, tools)
            .map(|ex| (ex, t.elapsed()))
            .map_err(|e| ScanError::InFile(job.path, Box::new(e)))
    });

    for job in jobs {
        if job_tx.send(job).is_err() {
            eprintln!("FATAL: worker pool is dead, aborting scan");
            break;
        }
    }
    drop(job_tx); // no more jobs: lets workers exit once the queue drains

    let mut parsed = 0;
    let mut failures = 0;
    for (done, result) in results_rx.into_iter().enumerate() {
        match result {
            Ok((ex, took)) => {
                println!(
                    "[{:>width$}/{total_jobs}] {} ({} pages, {:.1}s)",
                    done + 1,
                    ex.entry.path.display(),
                    ex.pages.len(),
                    took.as_secs_f64(),
                    width = total_jobs.to_string().len()
                );
                parsed += 1;
                kept.push(ex);
            }
            Err(e) => {
                eprintln!("ERROR: {e}");
                failures += 1;
            }
        }
    }
    for handle in handles {
        if let Err(panic) = handle.join() {
            eprintln!("ERROR: worker thread panicked: {:?}", panic);
        }
    }
    let parse_time = parse_started.elapsed();

    let build_started = Instant::now();
    let index = Index::build(roots, kept, config::workers());
    let build_time = build_started.elapsed();
    index.save(&index_path)?;

    println!(
        "INFO: parsed {parsed} file(s) in {:.1}s, indexed in {:.1}s",
        parse_time.as_secs_f64(),
        build_time.as_secs_f64()
    );
    println!(
        "INFO: index has {} files, {} pages, {} distinct words -> {}",
        index.files.len(),
        index.pages.len(),
        index.terms.len(),
        index_path.display()
    );
    if failures > 0 {
        eprintln!(
            "WARN: {failures} file(s) could not be read (see errors above), they will be retried next scan"
        );
    }
    println!("INFO: done in {:.1}s", started.elapsed().as_secs_f64());
    Ok(())
}
