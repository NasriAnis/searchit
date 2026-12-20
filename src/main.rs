use std::env;
use std::io::IsTerminal;
use std::path::Path;
use std::time::Instant;

pub mod config;
pub mod index;
pub mod scanner;
pub mod search;
pub mod server;
pub mod structure;
pub mod token;
pub mod workers;

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        help();
        return;
    }
    let ok = match args[1].as_str() {
        "help" | "--help" | "-h" => {
            help();
            true
        }
        "scan" => match scanner::scan::run(args) {
            Ok(_) => true,
            Err(e) => {
                eprintln!("ERROR: scan: {e}");
                false
            }
        },
        "search" => run_search(&args[2..]),
        "structure" => run_structure(&args[2..]),
        "serve" => match server::serve::run() {
            Ok(_) => true,
            Err(e) => {
                eprintln!("ERROR: {e}");
                false
            }
        },
        other => {
            eprintln!("ERROR: unknown command `{other}`");
            help();
            false
        }
    };
    if !ok {
        std::process::exit(1);
    }
}

fn run_search(args: &[String]) -> bool {
    let mut limit = config::TOP_RESULTS;
    let mut scope = search::Scope::Page;
    let mut words: Vec<&str> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-n" | "--limit" => match it.next().and_then(|n| n.parse().ok()) {
                Some(n) => limit = n,
                None => {
                    eprintln!("ERROR: {a} expects a number");
                    return false;
                }
            },
            "-s" | "--scope" => match it.next().and_then(|s| search::Scope::parse(s)) {
                Some(s) => scope = s,
                None => {
                    eprintln!("ERROR: {a} expects page, section or chapter");
                    return false;
                }
            },
            _ => words.push(a),
        }
    }
    // `search binary search tree` works without quotes
    let query = words.join(" ");
    if query.trim().is_empty() {
        println!("usage: searchit search [-n <count>] [-s page|section|chapter] <query...>");
        return false;
    }

    let t = Instant::now();
    let index = match index::Index::load(&config::index_path()) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("ERROR: {e}");
            return false;
        }
    };
    let load_time = t.elapsed();
    let t = Instant::now();
    let out = search::search(&index, &query, limit, scope);
    let search_time = t.elapsed();

    let color = std::io::stdout().is_terminal();
    let (bold, hl, dim, reset) = if color {
        ("\x1b[1m", "\x1b[1;33m", "\x1b[2m", "\x1b[0m")
    } else {
        ("", "", "", "")
    };

    if out.hits.is_empty() {
        println!("No results for \"{query}\".");
    }
    for (rank, hit) in out.hits.iter().enumerate() {
        let loc = search::locate(&index, scope, hit);
        let name = loc.file_name();
        if scope == search::Scope::Page {
            println!(
                "{bold}{:>2}. {name}{reset}  page {}  {dim}(score {:.2}){reset}",
                rank + 1,
                loc.best_page,
                hit.score
            );
        } else {
            let title = if loc.title.is_empty() {
                "Whole document"
            } else {
                loc.title
            };
            println!(
                "{bold}{:>2}. {title}{reset}  {dim}(score {:.2}){reset}",
                rank + 1,
                hit.score
            );
            println!(
                "    {name}  {}  {dim}{} matching page(s), best match on page {}{reset}",
                page_range(loc.first_page, loc.last_page),
                hit.matched_pages,
                loc.best_page
            );
        }
        println!(
            "    {dim}{}{reset}",
            file_url(&loc.file.path, loc.best_page, loc.file.kind)
        );
        let mut line = String::new();
        for f in &hit.snippet {
            if f.hit {
                line.push_str(&format!("{hl}{}{reset}", f.text));
            } else {
                line.push_str(&f.text);
            }
        }
        println!("    {line}\n");
    }
    println!(
        "{dim}{} matching {}(s) in {} files; loaded index in {:.0}ms, searched in {:.1}ms{reset}",
        out.matched,
        scope.as_str(),
        index.files.len(),
        load_time.as_secs_f64() * 1000.0,
        search_time.as_secs_f64() * 1000.0
    );
    true
}

/// Prints the chapters and sections detected in indexed files whose path
/// contains the given text, to check what section/chapter search works with.
fn run_structure(args: &[String]) -> bool {
    let filter = args.join(" ").to_lowercase();
    let index = match index::Index::load(&config::index_path()) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("ERROR: {e}");
            return false;
        }
    };
    let mut shown = 0;
    for (fid, file) in index.files.iter().enumerate() {
        if !file.path.to_string_lossy().to_lowercase().contains(&filter) {
            continue;
        }
        shown += 1;
        println!("{}", file.path.display());
        for (label, units) in [("chapter", &index.chapters), ("section", &index.sections)] {
            let list: Vec<_> = units
                .units
                .iter()
                .filter(|u| u.file == fid as u32)
                .collect();
            println!("  {} {label}(s):", list.len());
            for u in list {
                let first = index.pages[u.first_page as usize].number;
                let last = index.pages[u.last_page as usize].number;
                let title = if u.title.is_empty() {
                    "Whole document"
                } else {
                    &u.title
                };
                println!("    {:<14} {title}", page_range(first, last));
            }
        }
        println!();
    }
    if shown == 0 {
        println!("No indexed file matches \"{filter}\".");
    }
    true
}

fn page_range(first: u32, last: u32) -> String {
    if first == last {
        format!("page {first}")
    } else {
        format!("pages {first}–{last}")
    }
}

/// A `file://` URL most terminals make clickable; browsers' PDF viewers
/// honour `#page=N`.
fn file_url(path: &Path, page: u32, kind: index::Kind) -> String {
    let encoded: Vec<String> = path
        .to_string_lossy()
        .split('/')
        .map(|c| urlencoding::encode(c).into_owned())
        .collect();
    let mut url = format!("file://{}", encoded.join("/"));
    if kind == index::Kind::Pdf {
        url.push_str(&format!("#page={page}"));
    }
    url
}

fn help() {
    println!(
        "\
searchit - full-text search over your local documents

usage:
    searchit scan <dir> [<dir>...]       index pdf/html/txt/md files in these directories
    searchit scan                        re-sync the directories from the last scan
    searchit search [-n N] [-s SCOPE] <query...>
                                         search (use \"quotes\" for exact phrases);
                                         SCOPE = page (default), section or chapter
    searchit structure [<file name>]     show the chapters/sections detected in indexed files
    searchit serve                       web UI on http://{}

index location: {} (set SEARCHIT_DB to change it)",
        config::SERVING_IP_PORT,
        config::index_path().display()
    )
}
